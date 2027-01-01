//! The host API: every method an extension can call on Codeg, in one table.
//!
//! [`METHODS`] is the single source for three consumers:
//!
//! - the gateway (`codeg/extensions/gateway`) parses an incoming call with
//!   [`HostCall::parse`], which finds the method by name and deserializes its
//!   params into the method's own type, and checks the caller with
//!   [`MethodSpec::authorize`] before touching any service;
//! - [`crate::schema`] exports `api.schema.json` from it: every method's
//!   metadata plus the JSON Schema of its params and result, by name;
//! - the SDK generates its typed client (`codeg.conversations.sendPrompt(…)`)
//!   and `codeg.has(method)` from that file.
//!
//! # Conventions of every method
//!
//! - Params are a JSON object (by name, never by position). A method without
//!   params takes `{}`; `params` may also be left out.
//! - Results are always a JSON object, so a method can grow fields later.
//! - Field names are camelCase. Ids (conversations, folders, tasks,
//!   automations, runs) are opaque strings. Times are Unix epoch milliseconds
//!   (UTC). Lists that can be long are paged with an opaque `cursor`: pass the
//!   previous page's `nextCursor`; no `nextCursor` means the last page.
//! - Within API major version 1 methods and fields are only ever added. A
//!   value of an output enum may be added in a later minor version: treat an
//!   unknown one as "other".
//! - Errors are JSON-RPC errors with Codeg's codes ([`crate::error`]).
//!
//! # When a method may be called
//!
//! [`MethodSpec::authorize`] applies, in this order: the caller surface
//! (process or iframe panel, `method_not_found` otherwise), the capability
//! (`capability_denied`), and the hook rule (`invalid_state`): a call made
//! while handling a hook may only be to a method with
//! [`MethodSpec::allowed_in_hook`]. Those are the read-only methods, `log`,
//! `notify/*`, `storage/*`, `settings/get`, `secrets/*` (plan §6.3) and
//! `ui/*`, which only touch the panel and status-bar store and can neither
//! start an agent nor send a prompt. The rule keeps a hook handler from
//! starting what runs hooks again or waits on a lock the hook's caller
//! holds; it is not a security boundary.
//! Which calls are "while handling a hook" is the transport's call
//! ([`CallContext::in_hook`]): from API 1.4, when the process announces
//! `hookScopedCalls`, only a call tagged with a `hook/run` still waiting for
//! its answer (the request's `hookRun` member); otherwise, as before, every
//! call from the process while any `hook/run` to it is unanswered. Whether
//! the extension is enabled and its consent current is the gateway's own
//! check.

pub mod agents;
pub mod automations;
pub mod conversations;
pub mod folders;
pub mod logging;
pub mod notify;
pub mod permissions;
pub mod storage;
pub mod tasks;
pub mod timeline;
pub mod ui;
pub mod usage;

use std::borrow::Cow;
use std::fmt;

use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::capability::Capability;
use crate::error::{ExtError, ExtResult};

// Where a host API call comes from (the extension process or one of its
// iframe panels): defined with the runtime's call context, which carries it.
pub use crate::runtime::CallSurface;
use crate::runtime::{CallContext, RunMode};

/// Major version of the host API. Extensions declare it as the manifest's
/// `api`; the SDK's major version follows it.
pub const API_MAJOR: u32 = 1;

/// Minor version of the host API: at least the highest `since` in
/// [`METHODS`] and [`crate::frame::WINDOW_METHODS`] (a minor that only adds
/// fields has no method of its own).
///
/// 0: the phase-one methods. 1: `conversations/appendTimelineItem` and
/// `conversations/removeTimelineItem` (phase two). 2: the window methods a
/// frame calls (`ui/openUrl`, `ui/open`, `ui/launchPanel`). 3: page header
/// actions (`contributes.panels[].actions`, `ui/setPageAction`,
/// `frame/action`). 4: the hook rule per call (`initialize`'s
/// `hookScopedCalls`, a request's `hookRun`) and `git/status`'s `truncated`.
/// 5: status bar popovers (`contributes.statusBar[].popover`) and
/// `ui/statusBar`'s `compactText`. 6: the manifest's `keepPagesAlive`. 7: a
/// theme's `decor` (`contributes.themes[].decor`), and its looks for
/// components in what an iframe panel is told of the theme
/// ([`crate::frame::FrameTheme::decor`]); `turn.completed`'s `failure`. 8:
/// `turn.completed`'s `agentsAtWork`, and files dragged over an iframe panel
/// (`frame/watchFileDrag`, `frame/fileDrag`).
pub const API_MINOR: u32 = 8;

/// Default page size of paged lists.
pub const DEFAULT_PAGE_SIZE: u32 = 50;

/// Largest page size of paged lists.
pub const MAX_PAGE_SIZE: u32 = 200;

/// The page size a list method uses for `limit`: the default when it is
/// absent, otherwise `limit` clamped to `1..=MAX_PAGE_SIZE`.
pub fn page_size(limit: Option<u32>) -> u32 {
    limit.unwrap_or(DEFAULT_PAGE_SIZE).clamp(1, MAX_PAGE_SIZE)
}

// ---------------------------------------------------------------------------
// Versions, kinds, surfaces
// ---------------------------------------------------------------------------

/// A host API version: major and minor.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize, JsonSchema,
)]
#[serde(rename_all = "camelCase")]
pub struct ApiVersion {
    /// Major version; changes only with breaking changes.
    pub major: u32,
    /// Minor version; grows as methods and fields are added.
    pub minor: u32,
}

impl ApiVersion {
    /// The version this build of Codeg speaks.
    pub const CURRENT: ApiVersion = ApiVersion {
        major: API_MAJOR,
        minor: API_MINOR,
    };

    /// The version `major.minor`.
    pub const fn new(major: u32, minor: u32) -> Self {
        Self { major, minor }
    }

    /// Whether a host speaking this version offers `method` (same major, and
    /// a minor at least the method's `since`).
    pub fn offers(self, method: &MethodSpec) -> bool {
        self.major == API_MAJOR && self.minor >= method.since
    }
}

impl fmt::Display for ApiVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}", self.major, self.minor)
    }
}

/// Whether a method is a request (has a result) or a notification (does
/// not).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub enum MethodKind {
    /// A JSON-RPC request: send it with an `id`, get a result or an error.
    Request,
    /// A JSON-RPC notification: send it without an `id`; nothing comes back.
    Notification,
}

/// The wire name of a call surface: `process` or `frame`.
pub const fn surface_name(surface: CallSurface) -> &'static str {
    match surface {
        CallSurface::Process => "process",
        CallSurface::Frame => "frame",
    }
}

/// Callable from the extension process only.
pub const SURFACES_PROCESS: &[CallSurface] = &[CallSurface::Process];

/// Callable from the extension process and from its iframe panels.
pub const SURFACES_ALL: &[CallSurface] = &[CallSurface::Process, CallSurface::Frame];

/// Generates the JSON Schema of a method's params or result (a `$ref` into
/// the generator's definitions for named types).
pub type SchemaFn = fn(&mut SchemaGenerator) -> Schema;

/// The schema name (the `$defs` key) of a method's params or result type.
pub type SchemaNameFn = fn() -> Cow<'static, str>;

fn subschema<T: JsonSchema>(generator: &mut SchemaGenerator) -> Schema {
    generator.subschema_for::<T>()
}

/// One entry of the method table.
#[derive(Debug, Clone, Copy)]
pub struct MethodSpec {
    /// The method's id.
    pub method: Method,
    /// The method name on the wire, e.g. `conversations/sendPrompt`.
    pub name: &'static str,
    /// One line for the SDK's doc comment and the method reference.
    pub summary: &'static str,
    /// Request or notification.
    pub kind: MethodKind,
    /// The capability the caller must have been granted; `None` = every
    /// extension may call it.
    pub capability: Option<Capability>,
    /// Whether the method changes something (in Codeg, in the extension's
    /// storage, or in the outside world, e.g. a notification). Read-only
    /// methods and `log` have none.
    pub side_effects: bool,
    /// Whether the method may be called while the extension is handling a
    /// hook (plan §6.3). Everything else returns `invalid_state` then.
    pub allowed_in_hook: bool,
    /// Where the method may be called from.
    pub surfaces: &'static [CallSurface],
    /// The API minor version (of [`API_MAJOR`]) that added the method.
    pub since: u32,
    /// The API minor version that deprecated it, if any.
    pub deprecated_since: Option<u32>,
    /// The schema name of the params type.
    pub params_type: SchemaNameFn,
    /// The schema name of the result type (`null` for a notification).
    pub result_type: SchemaNameFn,
    /// The params' schema.
    pub params_schema: SchemaFn,
    /// The result's schema. A notification has no result; its entry
    /// describes `null` and is not exported.
    pub result_schema: SchemaFn,
}

impl MethodSpec {
    /// Whether this is a request (it has a result).
    pub fn is_request(&self) -> bool {
        self.kind == MethodKind::Request
    }

    /// Whether `surface` may call this method.
    pub fn allows_surface(&self, surface: CallSurface) -> bool {
        self.surfaces.contains(&surface)
    }

    /// Checks a call against the table: the surface, then the capability,
    /// then the hook rule. Pure and cheap; the gateway runs it before taking
    /// any lock.
    ///
    /// - `surface`: where the call came from;
    /// - `in_hook`: whether the call is made while handling a hook
    ///   ([`CallContext::in_hook`]);
    /// - `has_capability`: whether the extension was granted a capability.
    ///
    /// # Errors
    ///
    /// `method_not_found` when the surface may not call it,
    /// `capability_denied` when the capability is missing, `invalid_state`
    /// when it is called during a hook and is not hook-safe.
    pub fn authorize(
        &self,
        surface: CallSurface,
        in_hook: bool,
        has_capability: impl Fn(Capability) -> bool,
    ) -> ExtResult<()> {
        if !self.allows_surface(surface) {
            return Err(ExtError::method_not_found(format!(
                "`{}` cannot be called from {}",
                self.name,
                surface_name(surface)
            )));
        }
        if let Some(capability) = self.capability {
            if !has_capability(capability) {
                return Err(ExtError::capability_denied(format!(
                    "`{}` needs the `{capability}` capability",
                    self.name
                )));
            }
        }
        if in_hook && !self.allowed_in_hook {
            return Err(ExtError::invalid_state(format!(
                "`{}` cannot be called while handling a hook; return the hook result first, \
                 then call it",
                self.name
            )));
        }
        Ok(())
    }

    /// Whether the method may be called by a process running in settings
    /// migration mode (plan §4): only `log`, and `settings/get`, which then
    /// returns no secret values.
    pub fn allowed_in_migration(&self) -> bool {
        MIGRATION_METHODS.contains(&self.method)
    }

    /// [`MethodSpec::authorize`] for a call as the transport or the frame
    /// bridge received it, plus the migration-mode rule: in
    /// [`RunMode::Migrate`] every method but `log` and `settings/get` fails
    /// with `invalid_state`.
    ///
    /// # Errors
    ///
    /// As [`MethodSpec::authorize`], and `invalid_state` for a method a
    /// migrating process may not call.
    pub fn authorize_call(
        &self,
        ctx: &CallContext,
        has_capability: impl Fn(Capability) -> bool,
    ) -> ExtResult<()> {
        if ctx.mode == RunMode::Migrate && !self.allowed_in_migration() {
            return Err(ExtError::invalid_state(format!(
                "`{}` cannot be called while the extension migrates its settings",
                self.name
            )));
        }
        self.authorize(ctx.surface, ctx.in_hook, has_capability)
    }
}

/// The methods a process in settings migration mode may call.
pub const MIGRATION_METHODS: &[Method] = &[Method::Log, Method::SettingsGet];

/// The table entry for a method name; `None` when the host has no such
/// method.
pub fn method_spec(name: &str) -> Option<&'static MethodSpec> {
    Method::from_name(name).map(Method::spec)
}

/// Reads a call's `params` as `T`. Absent and `null` params read as `{}`;
/// positional (array) params are refused.
///
/// # Errors
///
/// `invalid_params` naming the method and serde's reason.
pub fn parse_params<T: DeserializeOwned>(method: &str, params: Option<Value>) -> ExtResult<T> {
    let value = match params {
        None | Some(Value::Null) => Value::Object(serde_json::Map::new()),
        Some(Value::Array(_)) => {
            return Err(ExtError::invalid_params(format!(
                "{method}: params must be an object, not an array"
            )))
        }
        Some(value) => value,
    };
    serde_json::from_value(value)
        .map_err(|error| ExtError::invalid_params(format!("{method}: {error}")))
}

// ---------------------------------------------------------------------------
// The table
// ---------------------------------------------------------------------------

/// Generates [`Method`], [`METHODS`] and [`HostCall`] from one list, so the
/// three can never disagree.
macro_rules! host_methods {
    ($(
        $variant:ident = $name:literal {
            summary: $summary:literal,
            kind: $kind:ident,
            capability: $capability:expr,
            params: $params:ty,
            result: $result:ty,
            side_effects: $side_effects:expr,
            in_hook: $in_hook:expr,
            surfaces: $surfaces:expr,
            since: $since:expr,
            deprecated_since: $deprecated_since:expr,
        }
    )*) => {
        /// A host API method. The order is the table's order.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub enum Method {
            $(
                #[doc = $summary]
                $variant,
            )*
        }

        impl Method {
            /// Every method, in table order.
            pub const ALL: &'static [Method] = &[$(Method::$variant,)*];

            /// The name on the wire.
            pub const fn name(self) -> &'static str {
                match self {
                    $(Method::$variant => $name,)*
                }
            }

            /// The method with this wire name.
            pub fn from_name(name: &str) -> Option<Method> {
                match name {
                    $($name => Some(Method::$variant),)*
                    _ => None,
                }
            }

            /// This method's table entry.
            pub fn spec(self) -> &'static MethodSpec {
                // `METHODS` is generated from the same list, in the same
                // order, so the discriminant is the index.
                &METHODS[self as usize]
            }
        }

        /// The method table: one entry per [`Method`], in the same order.
        pub static METHODS: &[MethodSpec] = &[
            $(
                MethodSpec {
                    method: Method::$variant,
                    name: $name,
                    summary: $summary,
                    kind: MethodKind::$kind,
                    capability: $capability,
                    side_effects: $side_effects,
                    allowed_in_hook: $in_hook,
                    surfaces: $surfaces,
                    since: $since,
                    deprecated_since: $deprecated_since,
                    params_type: <$params as JsonSchema>::schema_name,
                    result_type: <$result as JsonSchema>::schema_name,
                    params_schema: subschema::<$params>,
                    result_schema: subschema::<$result>,
                },
            )*
        ];

        /// A host API call with its params read into the method's own type:
        /// what the gateway dispatches on.
        // One value per call, never stored in bulk, so the size difference
        // between variants does not matter.
        #[allow(clippy::large_enum_variant)]
        #[derive(Debug, Clone, PartialEq)]
        pub enum HostCall {
            $(
                #[doc = $summary]
                $variant($params),
            )*
        }

        impl HostCall {
            /// Reads a call: finds `method` in the table and its `params` as
            /// the method's params type ([`parse_params`]).
            ///
            /// # Errors
            ///
            /// `method_not_found` for a name not in the table,
            /// `invalid_params` for params that do not match.
            pub fn parse(method: &str, params: Option<Value>) -> ExtResult<HostCall> {
                let Some(known) = Method::from_name(method) else {
                    return Err(ExtError::method_not_found(format!(
                        "Codeg has no host method `{method}`"
                    )));
                };
                match known {
                    $(Method::$variant => parse_params::<$params>(method, params).map(HostCall::$variant),)*
                }
            }

            /// Which method this is.
            pub fn method(&self) -> Method {
                match self {
                    $(HostCall::$variant(_) => Method::$variant,)*
                }
            }

            /// This call's table entry.
            pub fn spec(&self) -> &'static MethodSpec {
                self.method().spec()
            }
        }
    };
}

host_methods! {
    // ── conversations ──────────────────────────────────────────────────────
    ConversationsList = "conversations/list" {
        summary: "Lists conversations, most recently updated first, a page at a time.",
        kind: Request,
        capability: Some(Capability::ConversationsRead),
        params: conversations::ListConversationsParams,
        result: conversations::ConversationList,
        side_effects: false,
        in_hook: true,
        surfaces: SURFACES_ALL,
        since: 0,
        deprecated_since: None,
    }
    ConversationsGet = "conversations/get" {
        summary: "Reads one conversation.",
        kind: Request,
        capability: Some(Capability::ConversationsRead),
        params: conversations::GetConversationParams,
        result: conversations::Conversation,
        side_effects: false,
        in_hook: true,
        surfaces: SURFACES_ALL,
        since: 0,
        deprecated_since: None,
    }
    ConversationsMessages = "conversations/messages" {
        summary: "Reads a conversation's messages, newest page first.",
        kind: Request,
        capability: Some(Capability::ConversationsRead),
        params: conversations::ListMessagesParams,
        result: conversations::MessageList,
        side_effects: false,
        in_hook: true,
        surfaces: SURFACES_ALL,
        since: 0,
        deprecated_since: None,
    }
    ConversationsCreate = "conversations/create" {
        summary: "Creates a conversation in a workspace folder, without sending anything yet.",
        kind: Request,
        capability: Some(Capability::ConversationsWrite),
        params: conversations::CreateConversationParams,
        result: conversations::CreateConversationResult,
        side_effects: true,
        in_hook: false,
        surfaces: SURFACES_ALL,
        since: 0,
        deprecated_since: None,
    }
    ConversationsSendPrompt = "conversations/sendPrompt" {
        summary: "Sends a prompt to a conversation's agent, starting its session if needed.",
        kind: Request,
        capability: Some(Capability::ConversationsWrite),
        params: conversations::SendPromptParams,
        result: conversations::SendPromptResult,
        side_effects: true,
        in_hook: false,
        surfaces: SURFACES_ALL,
        since: 0,
        deprecated_since: None,
    }
    ConversationsCancel = "conversations/cancel" {
        summary: "Cancels the turn a conversation's agent is running.",
        kind: Request,
        capability: Some(Capability::ConversationsWrite),
        params: conversations::CancelConversationParams,
        result: conversations::CancelConversationResult,
        side_effects: true,
        in_hook: false,
        surfaces: SURFACES_ALL,
        since: 0,
        deprecated_since: None,
    }
    // ── permissions ────────────────────────────────────────────────────────
    PermissionsRespond = "permissions/respond" {
        summary: "Answers a pending permission request, under the same rules as the permission hook.",
        kind: Request,
        capability: Some(Capability::PermissionsRespond),
        params: permissions::RespondPermissionParams,
        result: permissions::RespondPermissionResult,
        side_effects: true,
        in_hook: false,
        surfaces: SURFACES_PROCESS,
        since: 0,
        deprecated_since: None,
    }
    // ── folders and git ────────────────────────────────────────────────────
    FoldersList = "folders/list" {
        summary: "Lists the workspace folders open in Codeg.",
        kind: Request,
        capability: Some(Capability::FoldersRead),
        params: folders::ListFoldersParams,
        result: folders::FolderList,
        side_effects: false,
        in_hook: true,
        surfaces: SURFACES_ALL,
        since: 0,
        deprecated_since: None,
    }
    FoldersGet = "folders/get" {
        summary: "Reads one workspace folder.",
        kind: Request,
        capability: Some(Capability::FoldersRead),
        params: folders::GetFolderParams,
        result: folders::Folder,
        side_effects: false,
        in_hook: true,
        surfaces: SURFACES_ALL,
        since: 0,
        deprecated_since: None,
    }
    GitStatus = "git/status" {
        summary: "Lists the changed and untracked files of a folder's git work tree.",
        kind: Request,
        capability: Some(Capability::FoldersRead),
        params: folders::GitStatusParams,
        result: folders::GitStatusResult,
        side_effects: false,
        in_hook: true,
        surfaces: SURFACES_ALL,
        since: 0,
        deprecated_since: None,
    }
    GitHead = "git/head" {
        summary: "Reads a folder's git HEAD: the current branch, or the detached commit.",
        kind: Request,
        capability: Some(Capability::FoldersRead),
        params: folders::GitHeadParams,
        result: folders::GitHead,
        side_effects: false,
        in_hook: true,
        surfaces: SURFACES_ALL,
        since: 0,
        deprecated_since: None,
    }
    // ── board tasks ────────────────────────────────────────────────────────
    TasksList = "tasks/list" {
        summary: "Lists board tasks, a page at a time.",
        kind: Request,
        capability: Some(Capability::TasksRead),
        params: tasks::ListTasksParams,
        result: tasks::TaskList,
        side_effects: false,
        in_hook: true,
        surfaces: SURFACES_ALL,
        since: 0,
        deprecated_since: None,
    }
    TasksGet = "tasks/get" {
        summary: "Reads one board task.",
        kind: Request,
        capability: Some(Capability::TasksRead),
        params: tasks::GetTaskParams,
        result: tasks::Task,
        side_effects: false,
        in_hook: true,
        surfaces: SURFACES_ALL,
        since: 0,
        deprecated_since: None,
    }
    TasksCreate = "tasks/create" {
        summary: "Creates a board task in the to-do column.",
        kind: Request,
        capability: Some(Capability::TasksWrite),
        params: tasks::CreateTaskParams,
        result: tasks::Task,
        side_effects: true,
        in_hook: false,
        surfaces: SURFACES_ALL,
        since: 0,
        deprecated_since: None,
    }
    TasksStart = "tasks/start" {
        summary: "Queues a to-do task to run.",
        kind: Request,
        capability: Some(Capability::TasksWrite),
        params: tasks::StartTaskParams,
        result: EmptyResult,
        side_effects: true,
        in_hook: false,
        surfaces: SURFACES_ALL,
        since: 0,
        deprecated_since: None,
    }
    TasksCancel = "tasks/cancel" {
        summary: "Cancels a queued or running task.",
        kind: Request,
        capability: Some(Capability::TasksWrite),
        params: tasks::CancelTaskParams,
        result: EmptyResult,
        side_effects: true,
        in_hook: false,
        surfaces: SURFACES_ALL,
        since: 0,
        deprecated_since: None,
    }
    TasksAddNote = "tasks/addNote" {
        summary: "Adds a note for the next run of a task waiting to run again.",
        kind: Request,
        capability: Some(Capability::TasksWrite),
        params: tasks::AddTaskNoteParams,
        result: EmptyResult,
        side_effects: true,
        in_hook: false,
        surfaces: SURFACES_ALL,
        since: 0,
        deprecated_since: None,
    }
    // ── automations ────────────────────────────────────────────────────────
    AutomationsList = "automations/list" {
        summary: "Lists automations.",
        kind: Request,
        capability: Some(Capability::AutomationsRead),
        params: automations::ListAutomationsParams,
        result: automations::AutomationList,
        side_effects: false,
        in_hook: true,
        surfaces: SURFACES_ALL,
        since: 0,
        deprecated_since: None,
    }
    AutomationsCreate = "automations/create" {
        summary: "Creates an automation that sends a prompt on a schedule or when run by hand.",
        kind: Request,
        capability: Some(Capability::AutomationsWrite),
        params: automations::CreateAutomationParams,
        result: automations::Automation,
        side_effects: true,
        in_hook: false,
        surfaces: SURFACES_ALL,
        since: 0,
        deprecated_since: None,
    }
    AutomationsRunNow = "automations/runNow" {
        summary: "Runs an automation now, outside its schedule.",
        kind: Request,
        capability: Some(Capability::AutomationsWrite),
        params: automations::RunAutomationParams,
        result: automations::RunAutomationResult,
        side_effects: true,
        in_hook: false,
        surfaces: SURFACES_ALL,
        since: 0,
        deprecated_since: None,
    }
    // ── notifications ──────────────────────────────────────────────────────
    NotifySystem = "notify/system" {
        summary: "Shows a desktop notification (a toast on a server backend).",
        kind: Request,
        capability: Some(Capability::Notify),
        params: notify::SystemNotificationParams,
        result: EmptyResult,
        side_effects: true,
        in_hook: true,
        surfaces: SURFACES_ALL,
        since: 0,
        deprecated_since: None,
    }
    NotifyToast = "notify/toast" {
        summary: "Shows a toast in the Codeg windows.",
        kind: Request,
        capability: Some(Capability::Notify),
        params: notify::ToastParams,
        result: EmptyResult,
        side_effects: true,
        in_hook: true,
        surfaces: SURFACES_ALL,
        since: 0,
        deprecated_since: None,
    }
    NotifyChannel = "notify/channel" {
        summary: "Sends a message to one of the user's configured IM channels.",
        kind: Request,
        capability: Some(Capability::Notify),
        params: notify::ChannelMessageParams,
        result: EmptyResult,
        side_effects: true,
        in_hook: true,
        surfaces: SURFACES_ALL,
        since: 0,
        deprecated_since: None,
    }
    // ── UI ─────────────────────────────────────────────────────────────────
    UiOpenPanel = "ui/openPanel" {
        summary: "Opens one of the extension's panels in the Codeg windows.",
        kind: Request,
        capability: None,
        params: ui::OpenPanelParams,
        result: EmptyResult,
        side_effects: true,
        in_hook: true,
        surfaces: SURFACES_ALL,
        since: 0,
        deprecated_since: None,
    }
    UiPanelPost = "ui/panelPost" {
        summary: "Replaces a declarative panel's spec and/or writes into its state.",
        kind: Notification,
        capability: None,
        params: crate::contrib::PanelPost,
        result: (),
        side_effects: true,
        in_hook: true,
        surfaces: SURFACES_PROCESS,
        since: 0,
        deprecated_since: None,
    }
    UiStatusBar = "ui/statusBar" {
        summary: "Sets one of the extension's status bar items.",
        kind: Notification,
        capability: None,
        params: crate::contrib::StatusBarItemUpdate,
        result: (),
        side_effects: true,
        in_hook: true,
        surfaces: SURFACES_PROCESS,
        since: 0,
        deprecated_since: None,
    }
    UiNavBadge = "ui/navBadge" {
        summary: "Sets the count badge of the extension's sidebar navigation entry.",
        kind: Notification,
        capability: None,
        params: crate::contrib::NavBadgeUpdate,
        result: (),
        side_effects: true,
        in_hook: true,
        surfaces: SURFACES_PROCESS,
        since: 0,
        deprecated_since: None,
    }
    // ── storage, settings, secrets ─────────────────────────────────────────
    StorageGet = "storage/get" {
        summary: "Reads a value from the extension's key-value storage.",
        kind: Request,
        capability: None,
        params: storage::StorageGetParams,
        result: storage::StorageGetResult,
        side_effects: false,
        in_hook: true,
        surfaces: SURFACES_ALL,
        since: 0,
        deprecated_since: None,
    }
    StorageSet = "storage/set" {
        summary: "Writes a value to the extension's key-value storage.",
        kind: Request,
        capability: None,
        params: storage::StorageSetParams,
        result: EmptyResult,
        side_effects: true,
        in_hook: true,
        surfaces: SURFACES_ALL,
        since: 0,
        deprecated_since: None,
    }
    StorageDelete = "storage/delete" {
        summary: "Deletes a value from the extension's key-value storage.",
        kind: Request,
        capability: None,
        params: storage::StorageDeleteParams,
        result: DeleteResult,
        side_effects: true,
        in_hook: true,
        surfaces: SURFACES_ALL,
        since: 0,
        deprecated_since: None,
    }
    StorageKeys = "storage/keys" {
        summary: "Lists the keys of the extension's key-value storage.",
        kind: Request,
        capability: None,
        params: storage::StorageKeysParams,
        result: storage::StorageKeysResult,
        side_effects: false,
        in_hook: true,
        surfaces: SURFACES_ALL,
        since: 0,
        deprecated_since: None,
    }
    SettingsGet = "settings/get" {
        summary: "Reads the extension's settings, as the user set them in its settings form.",
        kind: Request,
        capability: None,
        params: storage::SettingsGetParams,
        result: storage::SettingsValues,
        side_effects: false,
        in_hook: true,
        surfaces: SURFACES_PROCESS,
        since: 0,
        deprecated_since: None,
    }
    SecretsGet = "secrets/get" {
        summary: "Reads a secret from the extension's secret store.",
        kind: Request,
        capability: None,
        params: storage::SecretGetParams,
        result: storage::SecretGetResult,
        side_effects: false,
        in_hook: true,
        surfaces: SURFACES_PROCESS,
        since: 0,
        deprecated_since: None,
    }
    SecretsSet = "secrets/set" {
        summary: "Writes a secret to the extension's secret store.",
        kind: Request,
        capability: None,
        params: storage::SecretSetParams,
        result: EmptyResult,
        side_effects: true,
        in_hook: true,
        surfaces: SURFACES_PROCESS,
        since: 0,
        deprecated_since: None,
    }
    SecretsDelete = "secrets/delete" {
        summary: "Deletes a secret from the extension's secret store.",
        kind: Request,
        capability: None,
        params: storage::SecretDeleteParams,
        result: DeleteResult,
        side_effects: true,
        in_hook: true,
        surfaces: SURFACES_PROCESS,
        since: 0,
        deprecated_since: None,
    }
    // ── agents and usage ───────────────────────────────────────────────────
    AgentsList = "agents/list" {
        summary: "Lists the agents Codeg can run, with the models it knows for them.",
        kind: Request,
        capability: Some(Capability::AgentsRead),
        params: agents::ListAgentsParams,
        result: agents::AgentList,
        side_effects: false,
        in_hook: true,
        surfaces: SURFACES_ALL,
        since: 0,
        deprecated_since: None,
    }
    UsageSummary = "usage/summary" {
        summary: "Sums the token usage recorded in a time range.",
        kind: Request,
        capability: Some(Capability::UsageRead),
        params: usage::UsageSummaryParams,
        result: usage::UsageSummary,
        side_effects: false,
        in_hook: true,
        surfaces: SURFACES_ALL,
        since: 0,
        deprecated_since: None,
    }
    // ── logging ────────────────────────────────────────────────────────────
    Log = "log" {
        summary: "Writes a line to the extension's log (also kept by Codeg's own log).",
        kind: Notification,
        capability: None,
        params: logging::LogParams,
        result: (),
        side_effects: false,
        in_hook: true,
        surfaces: SURFACES_PROCESS,
        since: 0,
        deprecated_since: None,
    }
    // ── timeline (phase two, API 1.1) ──────────────────────────────────────
    ConversationsAppendTimelineItem = "conversations/appendTimelineItem" {
        summary: "Adds one of the extension's own items to a conversation's timeline, or replaces its data.",
        kind: Request,
        capability: Some(Capability::TimelineWrite),
        params: timeline::AppendTimelineItemParams,
        result: timeline::AppendTimelineItemResult,
        side_effects: true,
        in_hook: false,
        surfaces: SURFACES_PROCESS,
        since: 1,
        deprecated_since: None,
    }
    ConversationsRemoveTimelineItem = "conversations/removeTimelineItem" {
        summary: "Removes one of the extension's own items from a conversation's timeline.",
        kind: Request,
        capability: Some(Capability::TimelineWrite),
        params: timeline::RemoveTimelineItemParams,
        result: DeleteResult,
        side_effects: true,
        in_hook: false,
        surfaces: SURFACES_PROCESS,
        since: 1,
        deprecated_since: None,
    }
}

impl fmt::Display for Method {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

// ---------------------------------------------------------------------------
// Shared params and results
// ---------------------------------------------------------------------------

// Doc comments on wire types become the descriptions of the published JSON
// Schema, so they are written for extension authors.

/// No parameters: send `{}`, or leave `params` out.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EmptyParams {}

/// Success, with nothing more to say: `{}`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EmptyResult {}

/// Whether a delete found something to delete.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct DeleteResult {
    /// `true` when the entry existed and is gone now; `false` when there was
    /// nothing to delete.
    pub deleted: bool,
}

/// Token counts of one model call or one turn, as the agent reported them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsage {
    /// Input tokens.
    pub input_tokens: u64,
    /// Output tokens.
    pub output_tokens: u64,
    /// Input tokens written to the prompt cache.
    pub cache_creation_tokens: u64,
    /// Input tokens read from the prompt cache.
    pub cache_read_tokens: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::collections::BTreeSet;

    #[test]
    fn api_table_lists_every_method_once_in_enum_order() {
        assert_eq!(METHODS.len(), Method::ALL.len());
        let mut names = BTreeSet::new();
        for (index, (spec, method)) in METHODS.iter().zip(Method::ALL).enumerate() {
            assert_eq!(spec.method, *method, "entry {index}");
            assert_eq!(spec.name, method.name());
            assert!(
                names.insert(spec.name),
                "duplicate method name {}",
                spec.name
            );
            assert_eq!(Method::from_name(spec.name), Some(*method));
            assert_eq!(method.spec().name, spec.name);
            assert_eq!(method_spec(spec.name).map(|s| s.method), Some(*method));
            assert!(!spec.summary.is_empty(), "{} has no summary", spec.name);
            assert!(!spec.surfaces.is_empty(), "{} has no surface", spec.name);
            assert!(spec.allows_surface(CallSurface::Process), "{}", spec.name);
            // The table's minor version is the highest `since`.
            #[allow(clippy::absurd_extreme_comparisons)]
            let since_ok = spec.since <= API_MINOR;
            assert!(since_ok, "{}", spec.name);
            assert_eq!(spec.deprecated_since, None, "{}", spec.name);
        }
        assert_eq!(Method::from_name("conversations/delete"), None);
        assert!(method_spec("").is_none());
    }

    /// Every phase-one method of plan §6.2 (everything but the phase-two
    /// `timeline:write` pair), plus the `log` and three `ui/*` notifications.
    #[test]
    fn api_table_covers_the_phase_one_methods() {
        let expected = [
            "conversations/list",
            "conversations/get",
            "conversations/messages",
            "conversations/create",
            "conversations/sendPrompt",
            "conversations/cancel",
            "permissions/respond",
            "folders/list",
            "folders/get",
            "git/status",
            "git/head",
            "tasks/list",
            "tasks/get",
            "tasks/create",
            "tasks/start",
            "tasks/cancel",
            "tasks/addNote",
            "automations/list",
            "automations/create",
            "automations/runNow",
            "notify/system",
            "notify/toast",
            "notify/channel",
            "ui/openPanel",
            "ui/panelPost",
            "ui/statusBar",
            "ui/navBadge",
            "storage/get",
            "storage/set",
            "storage/delete",
            "storage/keys",
            "settings/get",
            "secrets/get",
            "secrets/set",
            "secrets/delete",
            "agents/list",
            "usage/summary",
            "log",
        ];
        // Phase one is API 1.0; phase two only appends (API 1.1).
        let actual: Vec<&str> = METHODS
            .iter()
            .filter(|spec| spec.since == 0)
            .map(|spec| spec.name)
            .collect();
        assert_eq!(actual, expected);
        let phase_two: Vec<&str> = METHODS
            .iter()
            .filter(|spec| spec.since == 1)
            .map(|spec| spec.name)
            .collect();
        assert_eq!(
            phase_two,
            [
                "conversations/appendTimelineItem",
                "conversations/removeTimelineItem"
            ]
        );
        // The newest method of either table (host methods, window methods)
        // is from 1.3; 1.4 and 1.5 only added fields.
        let newest = METHODS
            .iter()
            .map(|spec| spec.since)
            .chain(crate::frame::WINDOW_METHODS.iter().map(|spec| spec.since))
            .max();
        assert_eq!(newest, Some(3));
        assert!(newest <= Some(API_MINOR));

        let notifications: Vec<&str> = METHODS
            .iter()
            .filter(|spec| spec.kind == MethodKind::Notification)
            .map(|spec| spec.name)
            .collect();
        assert_eq!(
            notifications,
            ["ui/panelPost", "ui/statusBar", "ui/navBadge", "log"]
        );
    }

    #[test]
    fn api_table_capabilities_match_the_plan() {
        let expect = |name: &str, capability: Option<Capability>| {
            let spec = method_spec(name).expect(name);
            assert_eq!(spec.capability, capability, "{name}");
        };
        for name in [
            "conversations/list",
            "conversations/get",
            "conversations/messages",
        ] {
            expect(name, Some(Capability::ConversationsRead));
        }
        for name in [
            "conversations/create",
            "conversations/sendPrompt",
            "conversations/cancel",
        ] {
            expect(name, Some(Capability::ConversationsWrite));
        }
        expect("permissions/respond", Some(Capability::PermissionsRespond));
        for name in ["folders/list", "folders/get", "git/status", "git/head"] {
            expect(name, Some(Capability::FoldersRead));
        }
        for name in ["tasks/list", "tasks/get"] {
            expect(name, Some(Capability::TasksRead));
        }
        for name in [
            "tasks/create",
            "tasks/start",
            "tasks/cancel",
            "tasks/addNote",
        ] {
            expect(name, Some(Capability::TasksWrite));
        }
        expect("automations/list", Some(Capability::AutomationsRead));
        for name in ["automations/create", "automations/runNow"] {
            expect(name, Some(Capability::AutomationsWrite));
        }
        for name in ["notify/system", "notify/toast", "notify/channel"] {
            expect(name, Some(Capability::Notify));
        }
        expect("agents/list", Some(Capability::AgentsRead));
        expect("usage/summary", Some(Capability::UsageRead));
        for name in [
            "conversations/appendTimelineItem",
            "conversations/removeTimelineItem",
        ] {
            expect(name, Some(Capability::TimelineWrite));
        }
        for name in [
            "ui/openPanel",
            "ui/panelPost",
            "ui/statusBar",
            "ui/navBadge",
            "storage/get",
            "storage/set",
            "storage/delete",
            "storage/keys",
            "settings/get",
            "secrets/get",
            "secrets/set",
            "secrets/delete",
            "log",
        ] {
            expect(name, None);
        }
        // No method needs a hook or event capability: those gate manifest
        // declarations, not calls.
        for spec in METHODS {
            if let Some(capability) = spec.capability {
                assert!(
                    !capability.is_hook() && !capability.is_event(),
                    "{}",
                    spec.name
                );
            }
        }
    }

    /// Plan §6.3: during a hook only read-only methods, `log`, `notify/*`,
    /// `storage/*`, `settings/*` and `secrets/*` may be called (plus `ui/*`,
    /// which only touches the panel store); every other method with side
    /// effects, i.e. the mutations of conversations, permissions, tasks and
    /// automations, is refused.
    #[test]
    fn api_hook_safe_set_matches_plan_6_3() {
        let hook_safe_namespaces = ["log", "notify/", "storage/", "settings/", "secrets/", "ui/"];
        for spec in METHODS {
            let in_safe_namespace = hook_safe_namespaces
                .iter()
                .any(|prefix| spec.name == *prefix || spec.name.starts_with(prefix));
            let expected = !spec.side_effects || in_safe_namespace;
            assert_eq!(spec.allowed_in_hook, expected, "{}", spec.name);
        }
        for refused in [
            "conversations/create",
            "conversations/sendPrompt",
            "conversations/cancel",
            "permissions/respond",
            "tasks/create",
            "tasks/start",
            "tasks/cancel",
            "tasks/addNote",
            "automations/create",
            "automations/runNow",
            "conversations/appendTimelineItem",
            "conversations/removeTimelineItem",
        ] {
            let spec = method_spec(refused).expect(refused);
            assert!(!spec.allowed_in_hook, "{refused}");
            let error = spec
                .authorize(CallSurface::Process, true, |_| true)
                .expect_err(refused);
            assert_eq!(error.code, crate::error::ExtErrorCode::InvalidState);
        }
        for allowed in [
            "conversations/list",
            "git/head",
            "notify/toast",
            "storage/set",
            "settings/get",
            "secrets/set",
            "log",
        ] {
            let spec = method_spec(allowed).expect(allowed);
            spec.authorize(CallSurface::Process, true, |_| true)
                .expect(allowed);
        }
    }

    #[test]
    fn api_frame_cannot_reach_secrets_settings_permissions_or_notifications() {
        for name in [
            "permissions/respond",
            "settings/get",
            "secrets/get",
            "secrets/set",
            "secrets/delete",
            "ui/panelPost",
            "ui/statusBar",
            "ui/navBadge",
            "log",
        ] {
            let spec = method_spec(name).expect(name);
            assert!(!spec.allows_surface(CallSurface::Frame), "{name}");
            let error = spec
                .authorize(CallSurface::Frame, false, |_| true)
                .expect_err(name);
            assert_eq!(error.code, crate::error::ExtErrorCode::MethodNotFound);
        }
        let frame_callable = METHODS
            .iter()
            .filter(|spec| spec.allows_surface(CallSurface::Frame))
            .count();
        // The nine phase-one methods above, and the two timeline methods.
        assert_eq!(frame_callable, METHODS.len() - 11);
        // Only requests can come from a frame: it has no notification path.
        for spec in METHODS {
            if spec.allows_surface(CallSurface::Frame) {
                assert!(spec.is_request(), "{}", spec.name);
            }
        }
    }

    #[test]
    fn api_authorize_checks_capability_before_the_hook_rule() {
        let spec = Method::ConversationsSendPrompt.spec();
        let denied = spec
            .authorize(CallSurface::Process, true, |_| false)
            .expect_err("missing capability");
        assert_eq!(denied.code, crate::error::ExtErrorCode::CapabilityDenied);
        assert!(denied.message.contains("conversations:write"));
        spec.authorize(CallSurface::Process, false, |capability| {
            capability == Capability::ConversationsWrite
        })
        .expect("granted");
        // Methods without a capability need none.
        Method::StorageGet
            .spec()
            .authorize(CallSurface::Frame, false, |_| false)
            .expect("storage needs no capability");
    }

    fn call_context(surface: CallSurface, mode: RunMode, in_hook: bool) -> CallContext {
        CallContext {
            activation: crate::ids::ActivationRef::new(
                "acme.board".parse().expect("valid instance"),
                crate::ids::ActivationId::new("a1").expect("valid activation"),
            ),
            surface,
            frame: None,
            in_hook,
            mode,
            cancel: tokio_util::sync::CancellationToken::new(),
        }
    }

    #[test]
    fn api_migration_mode_allows_only_log_and_settings_get() {
        let migrating = call_context(CallSurface::Process, RunMode::Migrate, false);
        for spec in METHODS {
            let outcome = spec.authorize_call(&migrating, |_| true);
            if spec.allowed_in_migration() {
                outcome.expect(spec.name);
            } else {
                let error = outcome.expect_err(spec.name);
                assert_eq!(
                    error.code,
                    crate::error::ExtErrorCode::InvalidState,
                    "{}",
                    spec.name
                );
            }
        }
        let allowed: Vec<&str> = METHODS
            .iter()
            .filter(|spec| spec.allowed_in_migration())
            .map(|spec| spec.name)
            .collect();
        assert_eq!(allowed, ["settings/get", "log"]);

        // In normal mode the context's surface and hook flag apply.
        let in_hook = call_context(CallSurface::Process, RunMode::Normal, true);
        let error = Method::TasksCreate
            .spec()
            .authorize_call(&in_hook, |_| true)
            .expect_err("mutation in a hook");
        assert_eq!(error.code, crate::error::ExtErrorCode::InvalidState);
        let frame = call_context(CallSurface::Frame, RunMode::Normal, false);
        let error = Method::SecretsGet
            .spec()
            .authorize_call(&frame, |_| true)
            .expect_err("secrets from a frame");
        assert_eq!(error.code, crate::error::ExtErrorCode::MethodNotFound);
    }

    #[test]
    fn api_host_call_parses_params_into_the_methods_type() {
        let call = HostCall::parse(
            "conversations/list",
            Some(json!({ "folderId": "3", "limit": 20, "future": true })),
        )
        .expect("parse");
        assert_eq!(call.method(), Method::ConversationsList);
        assert_eq!(call.spec().name, "conversations/list");
        match call {
            HostCall::ConversationsList(params) => {
                assert_eq!(params.folder_id.as_deref(), Some("3"));
                assert_eq!(params.limit, Some(20));
                assert_eq!(params.cursor, None);
            }
            other => panic!("unexpected call {other:?}"),
        }

        // Absent and null params read as `{}`.
        for params in [None, Some(Value::Null), Some(json!({}))] {
            let call = HostCall::parse("folders/list", params).expect("parse");
            assert_eq!(call, HostCall::FoldersList(folders::ListFoldersParams {}));
        }

        let unknown = HostCall::parse("conversations/delete", None).expect_err("unknown");
        assert_eq!(unknown.code, crate::error::ExtErrorCode::MethodNotFound);

        let missing =
            HostCall::parse("conversations/get", Some(json!({}))).expect_err("missing id");
        assert_eq!(missing.code, crate::error::ExtErrorCode::InvalidParams);
        assert!(missing.message.starts_with("conversations/get"));

        let positional =
            HostCall::parse("conversations/get", Some(json!(["1"]))).expect_err("positional");
        assert_eq!(positional.code, crate::error::ExtErrorCode::InvalidParams);
    }

    #[test]
    fn api_every_method_parses_from_minimal_params() {
        // The smallest valid params of each method: proves every params type
        // deserializes from camelCase JSON.
        let minimal = |method: Method| -> Value {
            match method {
                Method::ConversationsGet
                | Method::ConversationsMessages
                | Method::ConversationsCancel
                | Method::FoldersGet
                | Method::TasksGet
                | Method::TasksStart
                | Method::TasksCancel
                | Method::AutomationsRunNow => json!({ "id": "1" }),
                Method::ConversationsCreate => {
                    json!({ "folderId": "1", "agent": "claude_code" })
                }
                Method::ConversationsSendPrompt => json!({ "id": "1", "text": "hi" }),
                Method::PermissionsRespond => {
                    json!({ "requestId": "r1", "decision": "allow_once" })
                }
                Method::GitStatus | Method::GitHead => json!({ "folderId": "1" }),
                Method::TasksCreate => {
                    json!({ "folderId": "1", "title": "t", "prompt": "p" })
                }
                Method::TasksAddNote => json!({ "id": "1", "text": "note" }),
                Method::AutomationsCreate => {
                    json!({ "name": "n", "prompt": "p", "agent": "codex" })
                }
                Method::NotifySystem => json!({ "title": "t", "body": "b" }),
                Method::NotifyToast | Method::NotifyChannel => {
                    json!({ "message": "m", "text": "m" })
                }
                Method::UiOpenPanel => json!({ "panel": "board" }),
                Method::UiPanelPost => json!({ "panel": "board" }),
                Method::UiStatusBar => json!({ "id": "count" }),
                Method::UiNavBadge => json!({ "panel": "board" }),
                Method::StorageGet | Method::StorageDelete => json!({ "key": "k" }),
                Method::StorageSet => json!({ "key": "k", "value": 1 }),
                Method::SecretsGet | Method::SecretsDelete => json!({ "key": "token" }),
                Method::SecretsSet => json!({ "key": "token", "value": "s" }),
                Method::UsageSummary => json!({ "range": {} }),
                Method::Log => json!({ "level": "info", "message": "m" }),
                Method::ConversationsAppendTimelineItem => {
                    json!({ "conversationId": "1", "kind": "report", "id": "a", "data": {} })
                }
                Method::ConversationsRemoveTimelineItem => {
                    json!({ "conversationId": "1", "kind": "report", "id": "a" })
                }
                Method::ConversationsList
                | Method::FoldersList
                | Method::TasksList
                | Method::AutomationsList
                | Method::StorageKeys
                | Method::SettingsGet
                | Method::AgentsList => json!({}),
            }
        };
        for method in Method::ALL.iter().copied() {
            let call = HostCall::parse(method.name(), Some(minimal(method)))
                .unwrap_or_else(|error| panic!("{method}: {error}"));
            assert_eq!(call.method(), method);
        }
    }

    #[test]
    fn api_every_method_has_params_and_result_schemas() {
        let mut generator = SchemaGenerator::default();
        for spec in METHODS {
            let params = (spec.params_schema)(&mut generator);
            assert!(
                params.get("$ref").is_some() || params.get("type").is_some(),
                "{} params schema {params:?}",
                spec.name
            );
            assert!(!(spec.params_type)().is_empty(), "{}", spec.name);
            if spec.is_request() {
                let result = (spec.result_schema)(&mut generator);
                assert!(
                    result.get("$ref").is_some(),
                    "{} result {result:?}",
                    spec.name
                );
                assert!(!(spec.result_type)().is_empty(), "{}", spec.name);
            }
        }
        let definitions = generator.definitions();
        assert!(definitions.contains_key("ListConversationsParams"));
        assert!(definitions.contains_key("SendPromptResult"));
        assert!(definitions.contains_key("PanelPost"));
    }

    #[test]
    fn api_version_and_page_size() {
        assert_eq!(ApiVersion::CURRENT.to_string(), "1.8");
        assert_eq!(
            serde_json::to_value(ApiVersion::new(1, 2)).expect("serialize"),
            json!({ "major": 1, "minor": 2 })
        );
        let spec = Method::GitHead.spec();
        assert!(ApiVersion::CURRENT.offers(spec));
        assert!(!ApiVersion::new(2, 0).offers(spec));
        assert_eq!(page_size(None), DEFAULT_PAGE_SIZE);
        assert_eq!(page_size(Some(0)), 1);
        assert_eq!(page_size(Some(500)), MAX_PAGE_SIZE);
        assert_eq!(page_size(Some(10)), 10);
    }

    #[test]
    fn api_shared_types_wire_form() {
        assert_eq!(
            serde_json::to_value(EmptyResult {}).expect("serialize"),
            json!({})
        );
        let _: EmptyParams = serde_json::from_value(json!({ "ignored": 1 })).expect("deserialize");
        assert_eq!(
            serde_json::to_value(DeleteResult { deleted: true }).expect("serialize"),
            json!({ "deleted": true })
        );
        let usage = TokenUsage {
            input_tokens: 1,
            output_tokens: 2,
            cache_creation_tokens: 3,
            cache_read_tokens: 4,
        };
        assert_eq!(
            serde_json::to_value(usage).expect("serialize"),
            json!({
                "inputTokens": 1,
                "outputTokens": 2,
                "cacheCreationTokens": 3,
                "cacheReadTokens": 4
            })
        );
        assert_eq!(
            serde_json::to_value(CallSurface::Frame).expect("serialize"),
            json!("frame")
        );
        assert_eq!(
            serde_json::to_value(MethodKind::Notification).expect("serialize"),
            json!("notification")
        );
    }
}
