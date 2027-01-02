//! The JSON Schema export (plan §9.1): the files under `schema/` that the SDK,
//! the frontend's generated types and the method reference are made from.
//!
//! | File | Root | Extra sections |
//! |---|---|---|
//! | `manifest.schema.json` | the manifest (`codeg-extension.json`) | — |
//! | `theme-drawing.schema.json` | the file of a drawing a theme's decor names | — |
//! | `api.schema.json` | none (`$defs` only) | `x-codeg-api` (version), `x-codeg-methods` (the method table), `x-codeg-errors` (error codes), `x-codeg-panel-host-actions` (the actions a declarative panel can bind) |
//! | `protocol.schema.json` | one protocol line ([`crate::protocol::Message`]) | `x-codeg-protocol`, `x-codeg-methods` (the protocol's own methods), `x-codeg-hooks`, `x-codeg-events`, `x-codeg-contrib-kinds` (phase two: every `contrib/request` kind) |
//! | `frame.schema.json` | none | `x-codeg-frame`, `x-codeg-methods` (the frame bridge), `x-codeg-host-methods` (host methods a frame may call), `x-codeg-window-calls` (API 1.2: the methods the Codeg window answers for a frame; 1.3 adds `ui/setPageAction`), `x-codeg-mount-calls` (phase two: the calls of a file viewer's or a timeline item's frame panel) |
//! | `frontend.schema.json` | none | `x-codeg-events` (the frontend events and their payloads), `x-codeg-queries` (snapshot, deltas, the iframe panel's document), `x-codeg-commands` (every `extensions_*` command's params and result), `x-codeg-contrib-kinds`, `x-codeg-mount-calls` |
//!
//! Every file is a JSON Schema draft 2020-12 document; named types are under
//! `$defs`, sorted, and every `$ref` points into the same file. A type that
//! appears in several files has the same schema in each. Method entries refer
//! to their params and result as `{"$ref": "#/$defs/<Type>"}`.
//!
//! The files are generated, never edited: `cargo run -p codeg-extension
//! --example export_schema` rewrites them, and a test fails while the
//! committed files differ from what the code generates.

use std::io;
use std::path::{Path, PathBuf};

use schemars::generate::SchemaSettings;
use schemars::{Schema, SchemaGenerator};
use serde_json::{json, Map, Value};

use crate::api::timeline::TimelineItem;
use crate::api::{surface_name, ApiVersion, MethodKind, METHODS};
use crate::capability::{EventName, HookEvent};
use crate::cli_wire::{
    CallOutcome, DevLinkResponse, DevUnlinkResponse, InstallConfirmResponse,
    InstallPreviewResponse, LogsResponse, UninstallResponse, UpdatePreviewResponse,
};
use crate::contrib::{
    ContributionDelta, ContributionDeltas, ContributionDeltasQuery, ContributionSnapshot,
    ContributionsChanged, ExtensionNotification, InstallsChanged, OpenPanelRequest,
    PanelHostAction, CONTRIBUTIONS_CHANGED_EVENT, CONTRIBUTIONS_DELTA_EVENT,
    INSTALLS_CHANGED_EVENT, NOTIFY_EVENT, OPEN_PANEL_EVENT,
};
use crate::error::ExtErrorCode;
use crate::frame::{
    frame_methods, FrameActionParams, FrameBootstrap, FrameContext, FrameDocument,
    FrameFileDragParams, FrameReadyParams, FrameRequestParams, FrameResizeParams,
    FrameRevokedParams, FrameWatchFileDragParams, FrameWindowMessage, FRAME_ACTION,
    FRAME_BOOTSTRAP_ELEMENT_ID, FRAME_CONTEXT, FRAME_FILE_DRAG, FRAME_HELLO_TYPE,
    FRAME_PROTOCOL_VERSION, FRAME_READY, FRAME_REQUEST, FRAME_RESIZE, FRAME_REVOKED,
    FRAME_WATCH_FILE_DRAG, MAX_FRAME_HEIGHT, MAX_FRAME_LAUNCH_BYTES, WINDOW_METHODS,
};
use crate::hooks::{
    ConversationCreateInput, ConversationCreateOutput, HostToolBeforeInput, HostToolBeforeOutput,
    PermissionRequestInput, PermissionRequestOutput, PromptBeforeInput, PromptBeforeOutput,
    SessionOpenInput, SessionOpenOutput, WorkspaceOpenInput, WorkspaceOpenOutput,
    WorktreeCreateInput, WorktreeCreateOutput,
};
use crate::ids::{ConsentSha256, ExtensionId, InstanceId, PanelKey};
use crate::install::{
    ExtensionDetail, ExtensionListItem, ExtensionSourcesView, ExtensionUpdateStatus, IndexListing,
    IndexStatus, SourceSpec,
};
use crate::manifest::Manifest;
use crate::mounts::{
    AttachmentResolveInput, AttachmentResolveResult, AttachmentSearchInput, AttachmentSearchResult,
    ContribKind, FileViewerDocument, FileViewerReadParams, FileViewerWriteParams,
    FileViewerWriteResult, NewWorkspaceApplyInput, NewWorkspaceApplyResult,
    NewWorkspaceOptionsInput, NewWorkspaceOptionsResult, SlashCommandInput, SlashCommandResult,
    TimelineChanged, TimelineItemReadParams, ToolRenderInput, ToolRenderResult, UsageReportInput,
    UsageReportResult, WorkspaceBadgesInput, WorkspaceBadgesResult, FILE_VIEWER_READ,
    FILE_VIEWER_WRITE, TIMELINE_CHANGED_EVENT, TIMELINE_ITEM_READ,
};
use crate::protocol::{
    Direction, Message, PanelContext, JSONRPC_VERSION, MAX_MESSAGE_BYTES, PROTOCOL_METHODS,
};
use crate::settings::{SettingKey, SettingsTarget, SettingsView};

/// The meta-schema every exported document declares.
pub const META_SCHEMA: &str = "https://json-schema.org/draft/2020-12/schema";

/// The manifest's schema file.
pub const MANIFEST_SCHEMA_FILE: &str = "manifest.schema.json";
/// The schema file of a theme's drawings.
pub const DRAWING_SCHEMA_FILE: &str = "theme-drawing.schema.json";
/// The host API's schema file.
pub const API_SCHEMA_FILE: &str = "api.schema.json";
/// The process protocol's schema file.
pub const PROTOCOL_SCHEMA_FILE: &str = "protocol.schema.json";
/// The iframe bridge's schema file.
pub const FRAME_SCHEMA_FILE: &str = "frame.schema.json";
/// The frontend contract's schema file (contributions snapshot, deltas,
/// frontend events).
pub const FRONTEND_SCHEMA_FILE: &str = "frontend.schema.json";

/// Every exported file, in the order they are written.
pub const SCHEMA_FILES: [&str; 6] = [
    MANIFEST_SCHEMA_FILE,
    DRAWING_SCHEMA_FILE,
    API_SCHEMA_FILE,
    PROTOCOL_SCHEMA_FILE,
    FRAME_SCHEMA_FILE,
    FRONTEND_SCHEMA_FILE,
];

fn generator() -> SchemaGenerator {
    SchemaSettings::draft2020_12().into_generator()
}

fn named<T: schemars::JsonSchema>(generator: &mut SchemaGenerator) -> Value {
    generator.subschema_for::<T>().to_value()
}

/// Assembles a document: the meta-schema, the title and description, the
/// extra sections, the optional root `$ref`, and the definitions sorted by
/// name.
fn document(
    generator: &mut SchemaGenerator,
    title: &str,
    description: &str,
    root: Option<Value>,
    sections: Vec<(&str, Value)>,
) -> Value {
    let mut out = Map::new();
    out.insert("$schema".to_owned(), Value::String(META_SCHEMA.to_owned()));
    out.insert("title".to_owned(), Value::String(title.to_owned()));
    out.insert(
        "description".to_owned(),
        Value::String(description.to_owned()),
    );
    if let Some(Value::Object(root)) = root {
        for (key, value) in root {
            out.insert(key, value);
        }
    }
    for (key, value) in sections {
        out.insert(key.to_owned(), value);
    }
    let mut definitions: Vec<(String, Value)> =
        generator.take_definitions(true).into_iter().collect();
    definitions.sort_by(|a, b| a.0.cmp(&b.0));
    out.insert(
        "$defs".to_owned(),
        Value::Object(definitions.into_iter().collect()),
    );
    Value::Object(out)
}

/// `manifest.schema.json`: the schema of `codeg-extension.json`.
pub fn manifest_schema() -> Value {
    let schema: Schema = generator().into_root_schema_for::<Manifest>();
    let mut value = schema.to_value();
    if let Value::Object(map) = &mut value {
        if let Some(Value::Object(definitions)) = map.remove("$defs") {
            let mut sorted: Vec<(String, Value)> = definitions.into_iter().collect();
            sorted.sort_by(|a, b| a.0.cmp(&b.0));
            map.insert(
                "$defs".to_owned(),
                Value::Object(sorted.into_iter().collect()),
            );
        }
    }
    value
}

/// `theme-drawing.schema.json`: the schema of a file `decor.art` names.
pub fn drawing_schema() -> Value {
    let (root, definitions) = crate::manifest::drawing_schema();
    let mut generator = generator();
    generator.definitions_mut().extend(definitions);
    document(
        &mut generator,
        "Theme drawing",
        "A drawing a theme's decor uses: shapes of numbers, colors and path data, in units of its own box.",
        Some(root),
        Vec::new(),
    )
}

/// `api.schema.json`: every host API method with its metadata and the
/// schemas of its params and result.
pub fn api_schema() -> Value {
    let mut generator = generator();
    let mut methods = Vec::with_capacity(METHODS.len());
    for spec in METHODS {
        let mut entry = Map::new();
        entry.insert("name".to_owned(), json!(spec.name));
        entry.insert(
            "kind".to_owned(),
            json!(match spec.kind {
                MethodKind::Request => "request",
                MethodKind::Notification => "notification",
            }),
        );
        entry.insert("summary".to_owned(), json!(spec.summary));
        entry.insert(
            "capability".to_owned(),
            spec.capability
                .map_or(Value::Null, |capability| json!(capability.as_str())),
        );
        entry.insert("sideEffects".to_owned(), json!(spec.side_effects));
        entry.insert("allowedInHook".to_owned(), json!(spec.allowed_in_hook));
        entry.insert(
            "allowedInMigration".to_owned(),
            json!(spec.allowed_in_migration()),
        );
        entry.insert(
            "surfaces".to_owned(),
            Value::Array(
                spec.surfaces
                    .iter()
                    .map(|surface| json!(surface_name(*surface)))
                    .collect(),
            ),
        );
        entry.insert("since".to_owned(), json!(spec.since));
        if let Some(deprecated) = spec.deprecated_since {
            entry.insert("deprecatedSince".to_owned(), json!(deprecated));
        }
        entry.insert(
            "params".to_owned(),
            (spec.params_schema)(&mut generator).to_value(),
        );
        if spec.is_request() {
            entry.insert(
                "result".to_owned(),
                (spec.result_schema)(&mut generator).to_value(),
            );
        }
        methods.push(Value::Object(entry));
    }
    let errors: Vec<Value> = ExtErrorCode::KNOWN
        .iter()
        .map(|code| json!({ "code": code.code(), "name": code.name() }))
        .collect();
    let host_actions = named::<PanelHostAction>(&mut generator);
    document(
        &mut generator,
        "Codeg extension host API",
        "Every method an extension can call on Codeg (`x-codeg-methods`), with the schemas of its params and result. Params are always an object; results are always an object. Ids are strings, times are Unix epoch milliseconds, lists are paged with an opaque `cursor`.",
        None,
        vec![
            (
                "x-codeg-api",
                json!({ "major": ApiVersion::CURRENT.major, "minor": ApiVersion::CURRENT.minor }),
            ),
            ("x-codeg-methods", Value::Array(methods)),
            ("x-codeg-errors", Value::Array(errors)),
            ("x-codeg-panel-host-actions", host_actions),
        ],
    )
}

fn hook_schemas(event: HookEvent, generator: &mut SchemaGenerator) -> (Value, Value) {
    match event {
        HookEvent::SessionOpenBefore => (
            named::<SessionOpenInput>(generator),
            named::<SessionOpenOutput>(generator),
        ),
        HookEvent::PromptBefore => (
            named::<PromptBeforeInput>(generator),
            named::<PromptBeforeOutput>(generator),
        ),
        HookEvent::PermissionRequest => (
            named::<PermissionRequestInput>(generator),
            named::<PermissionRequestOutput>(generator),
        ),
        HookEvent::HostToolBefore => (
            named::<HostToolBeforeInput>(generator),
            named::<HostToolBeforeOutput>(generator),
        ),
        HookEvent::WorktreeCreateBefore => (
            named::<WorktreeCreateInput>(generator),
            named::<WorktreeCreateOutput>(generator),
        ),
        HookEvent::WorkspaceOpenBefore => (
            named::<WorkspaceOpenInput>(generator),
            named::<WorkspaceOpenOutput>(generator),
        ),
        HookEvent::ConversationCreateBefore => (
            named::<ConversationCreateInput>(generator),
            named::<ConversationCreateOutput>(generator),
        ),
    }
}

/// The input and result schemas of a `contrib/request` kind.
fn contrib_kind_schemas(kind: ContribKind, generator: &mut SchemaGenerator) -> (Value, Value) {
    match kind {
        ContribKind::ToolRender => (
            named::<ToolRenderInput>(generator),
            named::<ToolRenderResult>(generator),
        ),
        ContribKind::SlashCommand => (
            named::<SlashCommandInput>(generator),
            named::<SlashCommandResult>(generator),
        ),
        ContribKind::AttachmentSearch => (
            named::<AttachmentSearchInput>(generator),
            named::<AttachmentSearchResult>(generator),
        ),
        ContribKind::AttachmentResolve => (
            named::<AttachmentResolveInput>(generator),
            named::<AttachmentResolveResult>(generator),
        ),
        ContribKind::WorkspaceBadges => (
            named::<WorkspaceBadgesInput>(generator),
            named::<WorkspaceBadgesResult>(generator),
        ),
        ContribKind::NewWorkspaceOptions => (
            named::<NewWorkspaceOptionsInput>(generator),
            named::<NewWorkspaceOptionsResult>(generator),
        ),
        ContribKind::NewWorkspaceApply => (
            named::<NewWorkspaceApplyInput>(generator),
            named::<NewWorkspaceApplyResult>(generator),
        ),
        ContribKind::UsageReport => (
            named::<UsageReportInput>(generator),
            named::<UsageReportResult>(generator),
        ),
    }
}

/// `x-codeg-contrib-kinds` (phase two): every `contrib/request` kind, which
/// declarations it serves, and its input and result.
fn contrib_kinds(generator: &mut SchemaGenerator) -> Value {
    let mut kinds = Vec::with_capacity(ContribKind::ALL.len());
    for kind in ContribKind::ALL.iter().copied() {
        let (input, result) = contrib_kind_schemas(kind, generator);
        kinds.push(json!({
            "kind": kind.as_str(),
            "contribution": serde_json::to_value(kind.contribution()).unwrap_or(Value::Null),
            "input": input,
            "result": result,
        }));
    }
    Value::Array(kinds)
}

/// `x-codeg-mount-calls` (phase two): the frame bridge calls a mount
/// point's frame panel makes (a file viewer, a timeline item), served by the
/// window hosting it.
fn mount_frame_calls(generator: &mut SchemaGenerator) -> Value {
    json!([
        {
            "name": FILE_VIEWER_READ,
            "direction": "frameToHost",
            "kind": "request",
            "params": named::<FileViewerReadParams>(generator),
            "result": named::<FileViewerDocument>(generator),
        },
        {
            "name": FILE_VIEWER_WRITE,
            "direction": "frameToHost",
            "kind": "request",
            "params": named::<FileViewerWriteParams>(generator),
            "result": named::<FileViewerWriteResult>(generator),
        },
        {
            "name": TIMELINE_ITEM_READ,
            "direction": "frameToHost",
            "kind": "request",
            "params": named::<TimelineItemReadParams>(generator),
            "result": named::<TimelineItem>(generator),
        },
    ])
}

/// `x-codeg-window-calls` (API 1.2): the methods a frame calls on the Codeg
/// window that shows it ([`WINDOW_METHODS`]), answered there and never by the
/// gateway.
fn window_calls(generator: &mut SchemaGenerator) -> Value {
    Value::Array(
        WINDOW_METHODS
            .iter()
            .map(|spec| {
                json!({
                    "name": spec.name,
                    "direction": "frameToHost",
                    "kind": "request",
                    "summary": spec.summary,
                    "since": spec.since,
                    "params": (spec.params_schema)(generator).to_value(),
                    "result": (spec.result_schema)(generator).to_value(),
                })
            })
            .collect(),
    )
}

/// `protocol.schema.json`: one protocol line, and the protocol's own
/// methods, hooks and events.
pub fn protocol_schema() -> Value {
    let mut generator = generator();
    let root = named::<Message>(&mut generator);
    let mut methods = Vec::with_capacity(PROTOCOL_METHODS.len());
    for method in PROTOCOL_METHODS {
        let mut entry = Map::new();
        entry.insert("name".to_owned(), json!(method.name));
        entry.insert(
            "direction".to_owned(),
            json!(match method.direction {
                Direction::HostToExtension => "hostToExtension",
                Direction::ExtensionToHost => "extensionToHost",
                Direction::Both => "both",
            }),
        );
        entry.insert(
            "kind".to_owned(),
            json!(match method.kind {
                MethodKind::Request => "request",
                MethodKind::Notification => "notification",
            }),
        );
        entry.insert("summary".to_owned(), json!(method.summary));
        if let Some(timeout) = method.timeout {
            entry.insert(
                "timeoutMs".to_owned(),
                json!(u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX)),
            );
        }
        entry.insert(
            "params".to_owned(),
            (method.params_schema)(&mut generator).to_value(),
        );
        if method.kind == MethodKind::Request {
            entry.insert(
                "result".to_owned(),
                (method.result_schema)(&mut generator).to_value(),
            );
        }
        methods.push(Value::Object(entry));
    }
    let mut hooks = Vec::with_capacity(HookEvent::ALL.len());
    for event in HookEvent::ALL.iter().copied() {
        let (input, output) = hook_schemas(event, &mut generator);
        hooks.push(json!({
            "event": event.as_str(),
            "capability": event.required_capability().as_str(),
            "input": input,
            "output": output,
        }));
    }
    let mut events = Vec::with_capacity(EventName::ALL.len());
    for name in EventName::ALL.iter().copied() {
        let payload = crate::events::event_payload_schema(name, &mut generator).to_value();
        events.push(json!({
            "event": name.as_str(),
            "capability": name.required_capability().as_str(),
            "payload": payload,
        }));
    }
    let contrib_kinds = contrib_kinds(&mut generator);
    document(
        &mut generator,
        "Codeg extension process protocol",
        "JSON-RPC 2.0 over the extension process's stdin and stdout, one message per line (NDJSON). The document itself validates one line. `x-codeg-methods` lists the protocol's own methods; the host API the extension calls is in api.schema.json.",
        Some(root),
        vec![
            (
                "x-codeg-protocol",
                json!({
                    "jsonrpc": JSONRPC_VERSION,
                    "framing": "ndjson",
                    "maxMessageBytes": MAX_MESSAGE_BYTES,
                }),
            ),
            ("x-codeg-methods", Value::Array(methods)),
            ("x-codeg-hooks", Value::Array(hooks)),
            ("x-codeg-events", Value::Array(events)),
            ("x-codeg-contrib-kinds", contrib_kinds),
        ],
    )
}

/// `frame.schema.json`: the iframe bridge's bootstrap, hello and port
/// messages.
pub fn frame_schema() -> Value {
    let mut generator = generator();
    let bootstrap = named::<FrameBootstrap>(&mut generator);
    let hello = named::<FrameWindowMessage>(&mut generator);
    let message = named::<Message>(&mut generator);
    let any = json!(true);
    let methods = vec![
        json!({
            "name": FRAME_READY,
            "direction": "hostToFrame",
            "kind": "notification",
            "params": named::<FrameReadyParams>(&mut generator),
        }),
        json!({
            "name": FRAME_CONTEXT,
            "direction": "hostToFrame",
            "kind": "notification",
            "params": named::<FrameContext>(&mut generator),
        }),
        json!({
            "name": FRAME_REVOKED,
            "direction": "hostToFrame",
            "kind": "notification",
            "params": named::<FrameRevokedParams>(&mut generator),
        }),
        json!({
            "name": FRAME_ACTION,
            "direction": "hostToFrame",
            "kind": "notification",
            "params": named::<FrameActionParams>(&mut generator),
        }),
        json!({
            "name": FRAME_FILE_DRAG,
            "direction": "hostToFrame",
            "kind": "notification",
            "params": named::<FrameFileDragParams>(&mut generator),
        }),
        json!({
            "name": FRAME_REQUEST,
            "direction": "frameToHost",
            "kind": "request",
            "params": named::<FrameRequestParams>(&mut generator),
            "result": any,
        }),
        json!({
            "name": FRAME_RESIZE,
            "direction": "frameToHost",
            "kind": "notification",
            "params": named::<FrameResizeParams>(&mut generator),
        }),
        json!({
            "name": FRAME_WATCH_FILE_DRAG,
            "direction": "frameToHost",
            "kind": "notification",
            "params": named::<FrameWatchFileDragParams>(&mut generator),
        }),
    ];
    let mount_calls = mount_frame_calls(&mut generator);
    let window_calls = window_calls(&mut generator);
    document(
        &mut generator,
        "Codeg extension iframe bridge",
        "How an iframe panel and the Codeg window talk: the bootstrap the host injects (element id in `x-codeg-frame`), the hello the frame posts to its parent with a MessagePort, and the JSON-RPC 2.0 messages on that port. Host API methods a frame may call are listed in `x-codeg-host-methods`; their schemas are in api.schema.json. The methods the Codeg window answers itself for every frame are in `x-codeg-window-calls`.",
        None,
        vec![
            (
                "x-codeg-frame",
                json!({
                    "version": FRAME_PROTOCOL_VERSION,
                    "bootstrapElementId": FRAME_BOOTSTRAP_ELEMENT_ID,
                    "helloType": FRAME_HELLO_TYPE,
                    "maxHeight": MAX_FRAME_HEIGHT,
                    "maxLaunchBytes": MAX_FRAME_LAUNCH_BYTES,
                    "bootstrap": bootstrap,
                    "hello": hello,
                    "portMessage": message,
                }),
            ),
            ("x-codeg-methods", Value::Array(methods)),
            ("x-codeg-host-methods", json!(frame_methods())),
            ("x-codeg-window-calls", window_calls),
            ("x-codeg-mount-calls", mount_calls),
        ],
    )
}

/// One parameter of an `x-codeg-commands` entry.
struct CommandParam {
    /// The camelCase key the frontend sends.
    name: &'static str,
    /// Its schema (`$ref` for named types).
    schema: Value,
    /// Whether the frontend must send it; `Option` parameters may be left
    /// out.
    required: bool,
}

/// A parameter the frontend must send.
fn param<T: schemars::JsonSchema>(
    generator: &mut SchemaGenerator,
    name: &'static str,
) -> CommandParam {
    CommandParam {
        name,
        schema: named::<T>(generator),
        required: true,
    }
}

/// An `Option<T>` parameter: may be left out or `null`.
fn optional_param<T: schemars::JsonSchema>(
    generator: &mut SchemaGenerator,
    name: &'static str,
) -> CommandParam {
    CommandParam {
        name,
        schema: named::<Option<T>>(generator),
        required: false,
    }
}

/// The result of a command that answers `()`: `null` on the wire.
fn unit_result() -> Value {
    json!({ "type": "null" })
}

/// `{name, params: {<camelCase key>: <schema>}, required: [<key>…], result}`.
fn command(name: &str, params: Vec<CommandParam>, result: Value) -> Value {
    let mut properties = Map::new();
    let mut required = Vec::new();
    for param in params {
        if param.required {
            required.push(Value::String(param.name.to_owned()));
        }
        properties.insert(param.name.to_owned(), param.schema);
    }
    json!({
        "name": name,
        "params": Value::Object(properties),
        "required": Value::Array(required),
        "result": result,
    })
}

/// Every `extensions_*` command the frontend calls (`invoke` on the desktop,
/// `POST /api/<name>` on the server), in the order of
/// `contract-draft/commands.md` §2–3. Parameter keys are the camelCase form
/// of the Rust parameter names.
fn frontend_commands(g: &mut SchemaGenerator) -> Vec<Value> {
    vec![
        // Contributions and panels (plan §8).
        command(
            "extensions_contributions",
            vec![],
            named::<ContributionSnapshot>(g),
        ),
        command(
            "extensions_contribution_deltas",
            vec![param::<String>(g, "generation"), param::<u64>(g, "after")],
            named::<ContributionDeltas>(g),
        ),
        command(
            "extensions_panel_request",
            vec![
                param::<PanelKey>(g, "key"),
                param::<String>(g, "name"),
                optional_param::<Value>(g, "input"),
                optional_param::<PanelContext>(g, "context"),
            ],
            named::<CallOutcome>(g),
        ),
        command(
            "extensions_command_invoke",
            vec![
                param::<InstanceId>(g, "instance"),
                param::<String>(g, "command"),
                optional_param::<Value>(g, "args"),
            ],
            named::<CallOutcome>(g),
        ),
        command(
            "extensions_frame_open",
            // CCR FR2-1: `resourceBase` (P7b) is optional; without it the
            // document is P7a's single file.
            vec![
                param::<PanelKey>(g, "key"),
                optional_param::<String>(g, "resourceBase"),
            ],
            named::<FrameDocument>(g),
        ),
        // CCR FR2-1: desktop only (no Web route): this process's resource
        // origin for a frame, for the local workspace or a remote connection.
        command(
            "extensions_frame_resource_base",
            vec![optional_param::<i32>(g, "connectionId")],
            named::<String>(g),
        ),
        command(
            "extensions_frame_call",
            vec![
                param::<String>(g, "frameId"),
                param::<String>(g, "method"),
                optional_param::<Value>(g, "params"),
                optional_param::<PanelContext>(g, "context"),
            ],
            named::<CallOutcome>(g),
        ),
        command(
            "extensions_frame_close",
            vec![param::<String>(g, "frameId")],
            unit_result(),
        ),
        // The language a window shows, for "follow the system" (Codeg's own
        // interface, not an extension contribution).
        command(
            "extensions_set_shown_locale",
            vec![param::<String>(g, "locale")],
            unit_result(),
        ),
        // Install and manage (plan §9.3, §10.3, §10.4).
        command(
            "extensions_list",
            vec![],
            named::<Vec<ExtensionListItem>>(g),
        ),
        command(
            "extensions_get",
            vec![param::<InstanceId>(g, "instance")],
            named::<ExtensionDetail>(g),
        ),
        command(
            "extensions_parse_source",
            vec![param::<String>(g, "input")],
            named::<SourceSpec>(g),
        ),
        command(
            "extensions_preview_install",
            vec![param::<SourceSpec>(g, "source")],
            named::<InstallPreviewResponse>(g),
        ),
        command(
            "extensions_preview_update",
            vec![param::<ExtensionId>(g, "id")],
            named::<UpdatePreviewResponse>(g),
        ),
        command(
            "extensions_confirm_install",
            vec![
                param::<String>(g, "previewId"),
                param::<ConsentSha256>(g, "consent"),
            ],
            named::<InstallConfirmResponse>(g),
        ),
        command(
            "extensions_discard_preview",
            vec![param::<String>(g, "previewId")],
            unit_result(),
        ),
        command(
            "extensions_set_enabled",
            vec![param::<ExtensionId>(g, "id"), param::<bool>(g, "enabled")],
            named::<ExtensionListItem>(g),
        ),
        command(
            "extensions_uninstall",
            vec![param::<ExtensionId>(g, "id")],
            named::<UninstallResponse>(g),
        ),
        command(
            "extensions_restart",
            vec![param::<InstanceId>(g, "instance")],
            named::<ExtensionListItem>(g),
        ),
        command(
            "extensions_check_updates",
            vec![optional_param::<ExtensionId>(g, "id")],
            named::<Vec<ExtensionUpdateStatus>>(g),
        ),
        command(
            "extensions_logs",
            vec![
                param::<InstanceId>(g, "instance"),
                param::<u64>(g, "after"),
                optional_param::<u64>(g, "waitMs"),
            ],
            named::<LogsResponse>(g),
        ),
        command(
            "extensions_settings_get",
            vec![param::<InstanceId>(g, "instance")],
            named::<SettingsView>(g),
        ),
        command(
            "extensions_settings_save",
            vec![
                param::<InstanceId>(g, "instance"),
                param::<SettingsTarget>(g, "target"),
                param::<Map<String, Value>>(g, "values"),
            ],
            named::<SettingsView>(g),
        ),
        command(
            "extensions_settings_reset",
            vec![
                param::<InstanceId>(g, "instance"),
                param::<SettingsTarget>(g, "target"),
            ],
            named::<SettingsView>(g),
        ),
        command(
            "extensions_settings_set_secret",
            vec![
                param::<InstanceId>(g, "instance"),
                param::<SettingsTarget>(g, "target"),
                param::<SettingKey>(g, "key"),
                optional_param::<String>(g, "value"),
            ],
            named::<SettingsView>(g),
        ),
        command(
            "extensions_set_keep_pages_alive",
            vec![
                param::<InstanceId>(g, "instance"),
                param::<bool>(g, "enabled"),
            ],
            unit_result(),
        ),
        command(
            "extensions_set_auto_answer_permissions",
            vec![
                param::<InstanceId>(g, "instance"),
                param::<bool>(g, "enabled"),
            ],
            unit_result(),
        ),
        command(
            "extensions_open_url_origins",
            vec![param::<InstanceId>(g, "instance")],
            named::<Vec<String>>(g),
        ),
        command(
            "extensions_set_open_url_origin",
            vec![
                param::<InstanceId>(g, "instance"),
                param::<String>(g, "origin"),
                param::<bool>(g, "allowed"),
            ],
            named::<Vec<String>>(g),
        ),
        command(
            "extensions_sources_get",
            vec![],
            named::<ExtensionSourcesView>(g),
        ),
        command(
            "extensions_index_add",
            vec![param::<String>(g, "url")],
            named::<IndexStatus>(g),
        ),
        command(
            "extensions_index_remove",
            vec![param::<String>(g, "url")],
            unit_result(),
        ),
        command(
            "extensions_index_refresh",
            vec![optional_param::<String>(g, "url")],
            named::<Vec<IndexStatus>>(g),
        ),
        command(
            "extensions_index_entries",
            vec![param::<String>(g, "url")],
            named::<IndexListing>(g),
        ),
        command(
            "extensions_npm_set_registry",
            vec![optional_param::<String>(g, "url")],
            named::<ExtensionSourcesView>(g),
        ),
        command(
            "extensions_npm_set_token",
            vec![optional_param::<String>(g, "token")],
            named::<ExtensionSourcesView>(g),
        ),
        command(
            "extensions_dev_link",
            vec![
                param::<String>(g, "path"),
                optional_param::<ConsentSha256>(g, "consent"),
            ],
            named::<DevLinkResponse>(g),
        ),
        command(
            "extensions_dev_unlink",
            vec![param::<ExtensionId>(g, "id")],
            named::<DevUnlinkResponse>(g),
        ),
        // Phase two (plan §8.5): the mount points' requests and the
        // conversation timeline's extension items.
        command(
            "extensions_contrib_request",
            vec![
                param::<InstanceId>(g, "instance"),
                param::<ContribKind>(g, "kind"),
                param::<String>(g, "id"),
                optional_param::<Value>(g, "input"),
            ],
            named::<CallOutcome>(g),
        ),
        command(
            "extensions_timeline_items",
            vec![param::<String>(g, "conversationId")],
            named::<Vec<TimelineItem>>(g),
        ),
    ]
}

/// `frontend.schema.json`: the contributions snapshot, deltas, frontend
/// events and every `extensions_*` command.
pub fn frontend_schema() -> Value {
    let mut generator = generator();
    let commands = frontend_commands(&mut generator);
    let events = vec![
        json!({
            "name": CONTRIBUTIONS_CHANGED_EVENT,
            "payload": named::<ContributionsChanged>(&mut generator),
        }),
        json!({
            "name": CONTRIBUTIONS_DELTA_EVENT,
            "payload": named::<ContributionDelta>(&mut generator),
        }),
        json!({
            "name": OPEN_PANEL_EVENT,
            "payload": named::<OpenPanelRequest>(&mut generator),
        }),
        json!({
            "name": NOTIFY_EVENT,
            "payload": named::<ExtensionNotification>(&mut generator),
        }),
        json!({
            "name": INSTALLS_CHANGED_EVENT,
            "payload": named::<InstallsChanged>(&mut generator),
        }),
        json!({
            "name": TIMELINE_CHANGED_EVENT,
            "payload": named::<TimelineChanged>(&mut generator),
        }),
    ];
    let contrib_kinds = contrib_kinds(&mut generator);
    let mount_calls = mount_frame_calls(&mut generator);
    let snapshot = named::<ContributionSnapshot>(&mut generator);
    let deltas_query = named::<ContributionDeltasQuery>(&mut generator);
    let deltas = named::<ContributionDeltas>(&mut generator);
    let frame_document = named::<FrameDocument>(&mut generator);
    document(
        &mut generator,
        "Codeg extension frontend contract",
        "What the Codeg backend gives its frontend about extensions: the contributions snapshot, the seq-numbered deltas, the frontend events (`x-codeg-events`), and every `extensions_*` command (`x-codeg-commands`: `{name, params, required, result}`; `params` maps each camelCase parameter key to its schema, `required` lists the keys that must be sent, a `null` result is the unit answer).",
        None,
        vec![
            ("x-codeg-events", Value::Array(events)),
            (
                "x-codeg-queries",
                json!({
                    "snapshot": snapshot,
                    "deltasQuery": deltas_query,
                    "deltas": deltas,
                    "frameDocument": frame_document,
                }),
            ),
            ("x-codeg-commands", Value::Array(commands)),
            ("x-codeg-contrib-kinds", contrib_kinds),
            ("x-codeg-mount-calls", mount_calls),
        ],
    )
}

/// Every exported file and its content (pretty JSON with a final newline),
/// in [`SCHEMA_FILES`] order.
///
/// # Errors
///
/// Only if a document could not be serialized, which does not happen for
/// these `serde_json::Value`s.
pub fn render_schema_files() -> Result<Vec<(&'static str, String)>, serde_json::Error> {
    let documents = [
        (MANIFEST_SCHEMA_FILE, manifest_schema()),
        (DRAWING_SCHEMA_FILE, drawing_schema()),
        (API_SCHEMA_FILE, api_schema()),
        (PROTOCOL_SCHEMA_FILE, protocol_schema()),
        (FRAME_SCHEMA_FILE, frame_schema()),
        (FRONTEND_SCHEMA_FILE, frontend_schema()),
    ];
    let mut files = Vec::with_capacity(documents.len());
    for (name, value) in documents {
        let mut text = serde_json::to_string_pretty(&value)?;
        text.push('\n');
        files.push((name, text));
    }
    Ok(files)
}

/// Writes every exported file into `dir` (created when missing), returning
/// the paths written.
///
/// # Errors
///
/// The first I/O error.
pub fn write_schema_files(dir: &Path) -> io::Result<Vec<PathBuf>> {
    std::fs::create_dir_all(dir)?;
    let files = render_schema_files().map_err(io::Error::other)?;
    let mut written = Vec::with_capacity(files.len());
    for (name, text) in files {
        let path = dir.join(name);
        std::fs::write(&path, text)?;
        written.push(path);
    }
    Ok(written)
}

/// The directory the committed schemas live in: `schema/` of this package.
pub fn committed_schema_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("schema")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    fn collect_refs(value: &Value, out: &mut Vec<String>) {
        match value {
            Value::Object(map) => {
                for (key, child) in map {
                    if key == "$ref" {
                        if let Value::String(reference) = child {
                            out.push(reference.clone());
                        }
                    } else {
                        collect_refs(child, out);
                    }
                }
            }
            Value::Array(items) => {
                for item in items {
                    collect_refs(item, out);
                }
            }
            _ => {}
        }
    }

    fn all_documents() -> Vec<(&'static str, Value)> {
        vec![
            (MANIFEST_SCHEMA_FILE, manifest_schema()),
            (DRAWING_SCHEMA_FILE, drawing_schema()),
            (API_SCHEMA_FILE, api_schema()),
            (PROTOCOL_SCHEMA_FILE, protocol_schema()),
            (FRAME_SCHEMA_FILE, frame_schema()),
            (FRONTEND_SCHEMA_FILE, frontend_schema()),
        ]
    }

    #[test]
    fn schema_documents_are_self_contained_draft_2020_12() {
        for (name, document) in all_documents() {
            assert_eq!(document["$schema"], json!(META_SCHEMA), "{name}");
            let definitions = document["$defs"]
                .as_object()
                .unwrap_or_else(|| panic!("{name} has no $defs"));
            assert!(!definitions.is_empty(), "{name}");
            let mut refs = Vec::new();
            collect_refs(&document, &mut refs);
            assert!(!refs.is_empty(), "{name}");
            for reference in refs {
                let target = reference
                    .strip_prefix("#/$defs/")
                    .unwrap_or_else(|| panic!("{name}: foreign $ref {reference}"));
                assert!(
                    definitions.contains_key(target),
                    "{name}: dangling {reference}"
                );
            }
            let keys: Vec<&String> = definitions.keys().collect();
            let mut sorted = keys.clone();
            sorted.sort();
            assert_eq!(keys, sorted, "{name}: $defs not sorted");
        }
    }

    /// schemars resolves two types with the same name by appending a digit;
    /// that would publish confusing names, so names must be unique.
    #[test]
    fn schema_documents_have_no_name_collisions() {
        for (name, document) in all_documents() {
            let definitions = document["$defs"].as_object().expect("$defs");
            for key in definitions.keys() {
                let trimmed = key.trim_end_matches(|c: char| c.is_ascii_digit());
                if trimmed.len() < key.len() && definitions.contains_key(trimmed) {
                    panic!("{name}: {key} collides with {trimmed}");
                }
            }
        }
    }

    /// The frontend and the SDK merge the documents into one set of types: a
    /// name used in several documents must mean the same schema.
    #[test]
    fn schema_shared_names_mean_the_same_type_in_every_document() {
        let mut seen: BTreeMap<String, (&'static str, Value)> = BTreeMap::new();
        for (name, document) in all_documents() {
            let definitions = document["$defs"].as_object().expect("$defs");
            for (key, schema) in definitions {
                match seen.get(key) {
                    Some((first, earlier)) => {
                        assert_eq!(earlier, schema, "{key} differs between {first} and {name}")
                    }
                    None => {
                        seen.insert(key.clone(), (name, schema.clone()));
                    }
                }
            }
        }
    }

    #[test]
    fn schema_api_document_lists_every_method() {
        let document = api_schema();
        let methods = document["x-codeg-methods"].as_array().expect("methods");
        assert_eq!(methods.len(), METHODS.len());
        for (entry, spec) in methods.iter().zip(METHODS) {
            assert_eq!(entry["name"], json!(spec.name));
            assert!(entry["params"]["$ref"].is_string(), "{}", spec.name);
            assert_eq!(
                entry.get("result").is_some(),
                spec.is_request(),
                "{}",
                spec.name
            );
        }
        let send = methods
            .iter()
            .find(|entry| entry["name"] == json!("conversations/sendPrompt"))
            .expect("sendPrompt");
        assert_eq!(send["capability"], json!("conversations:write"));
        assert_eq!(send["allowedInHook"], json!(false));
        assert_eq!(send["surfaces"], json!(["process", "frame"]));
        assert_eq!(
            send["result"],
            json!({ "$ref": "#/$defs/SendPromptResult" })
        );
        assert_eq!(document["x-codeg-api"], json!({ "major": 1, "minor": 8 }));
        assert_eq!(
            document["x-codeg-errors"].as_array().map(Vec::len),
            Some(ExtErrorCode::KNOWN.len())
        );
    }

    #[test]
    fn schema_frame_document_lists_the_window_calls() {
        let document = frame_schema();
        let calls = document["x-codeg-window-calls"]
            .as_array()
            .expect("window calls");
        let names: Vec<&str> = calls
            .iter()
            .map(|entry| entry["name"].as_str().expect("name"))
            .collect();
        assert_eq!(
            names,
            [
                "ui/openUrl",
                "ui/open",
                "ui/launchPanel",
                "ui/setPageAction"
            ]
        );
        for entry in calls {
            let since = if entry["name"] == json!("ui/setPageAction") {
                3
            } else {
                2
            };
            assert_eq!(entry["since"], json!(since));
            assert!(entry["params"]["$ref"].is_string(), "{entry}");
            assert!(entry["result"]["$ref"].is_string(), "{entry}");
        }
        assert_eq!(
            calls[0]["result"],
            json!({ "$ref": "#/$defs/OpenUrlResult" })
        );
        // Not host methods: not in the frame's host method list.
        let host = document["x-codeg-host-methods"]
            .as_array()
            .expect("host methods");
        for name in names {
            assert!(!host.contains(&json!(name)), "{name}");
        }
        assert_eq!(
            document["x-codeg-frame"]["maxLaunchBytes"],
            json!(MAX_FRAME_LAUNCH_BYTES)
        );
        let definitions = document["$defs"].as_object().expect("$defs");
        for name in [
            "FrameFont",
            "FrameLaunch",
            "LaunchPanelParams",
            "OpenTargetParams",
            "SetPageActionParams",
            "FrameActionParams",
        ] {
            assert!(definitions.contains_key(name), "{name}");
        }
        // `frame/action` is one of the bridge's host → frame notifications.
        let action = document["x-codeg-methods"]
            .as_array()
            .expect("methods")
            .iter()
            .find(|entry| entry["name"] == json!("frame/action"))
            .expect("frame/action");
        assert_eq!(action["direction"], json!("hostToFrame"));
        assert_eq!(action["kind"], json!("notification"));
        assert_eq!(
            action["params"],
            json!({ "$ref": "#/$defs/FrameActionParams" })
        );
    }

    #[test]
    fn schema_protocol_document_covers_hooks_events_and_methods() {
        let document = protocol_schema();
        assert_eq!(document["$ref"], json!("#/$defs/Message"));
        assert_eq!(
            document["x-codeg-hooks"].as_array().map(Vec::len),
            Some(HookEvent::ALL.len())
        );
        assert_eq!(
            document["x-codeg-events"].as_array().map(Vec::len),
            Some(EventName::ALL.len())
        );
        assert_eq!(
            document["x-codeg-methods"].as_array().map(Vec::len),
            Some(PROTOCOL_METHODS.len())
        );
        let definitions = document["$defs"].as_object().expect("$defs");
        for name in [
            "InitializeParams",
            "HookPayload",
            "ExtensionEvent",
            "TaskChangedEvent",
        ] {
            assert!(definitions.contains_key(name), "{name}");
        }
    }

    #[test]
    fn schema_frontend_document_lists_every_command() {
        let document = frontend_schema();
        let commands = document["x-codeg-commands"].as_array().expect("commands");
        // contract-draft/commands.md §2 (7, and CCR FR2-1's desktop-only
        // `extensions_frame_resource_base`), §3 (26), the two of phase two
        // (§2b), `extensions_set_shown_locale`, the two of `ui/openUrl`'s
        // always-allowed web sites, and `extensions_set_keep_pages_alive`.
        assert_eq!(commands.len(), 40);
        let mut names = std::collections::BTreeSet::new();
        for entry in commands {
            let name = entry["name"].as_str().expect("name");
            assert!(name.starts_with("extensions_"), "{name}");
            assert!(names.insert(name.to_owned()), "{name} listed twice");
            let params = entry["params"].as_object().expect("params");
            for key in params.keys() {
                assert!(!key.contains('_'), "{name}: {key} is not camelCase");
            }
            for key in entry["required"].as_array().expect("required") {
                let key = key.as_str().expect("key");
                assert!(params.contains_key(key), "{name}: {key} not a param");
            }
            assert!(entry.get("result").is_some(), "{name}");
        }
        fn find<'a>(commands: &'a [Value], name: &str) -> &'a Value {
            commands
                .iter()
                .find(|entry| entry["name"] == json!(name))
                .unwrap_or_else(|| panic!("{name} missing"))
        }
        let list = find(commands, "extensions_list");
        assert_eq!(
            list["result"]["items"],
            json!({ "$ref": "#/$defs/ExtensionListItem" })
        );
        let logs = find(commands, "extensions_logs");
        assert_eq!(logs["required"], json!(["instance", "after"]));
        assert!(logs["params"]["waitMs"].is_object());
        let secret = find(commands, "extensions_settings_set_secret");
        assert_eq!(
            secret["params"]["key"],
            json!({ "$ref": "#/$defs/SettingKey" })
        );
        assert_eq!(
            find(commands, "extensions_frame_close")["result"],
            json!({ "type": "null" })
        );
        assert_eq!(
            find(commands, "extensions_get")["result"],
            json!({ "$ref": "#/$defs/ExtensionDetail" })
        );
        let definitions = document["$defs"].as_object().expect("$defs");
        for name in [
            "ExtensionSourcesView",
            "IndexListing",
            "SourceSpec",
            "SettingsView",
            "CallOutcome",
            "PanelContext",
            "DevLinkResponse",
        ] {
            assert!(definitions.contains_key(name), "{name}");
        }
    }

    #[test]
    fn schema_manifest_root_is_the_manifest() {
        let document = manifest_schema();
        assert_eq!(document["title"], json!("Manifest"));
        assert_eq!(document["type"], json!("object"));
        assert!(document["properties"]["id"].is_object());
    }

    #[test]
    fn schema_render_is_deterministic() {
        let first = render_schema_files().expect("render");
        let second = render_schema_files().expect("render");
        assert_eq!(first, second);
        assert_eq!(
            first.iter().map(|(name, _)| *name).collect::<Vec<_>>(),
            SCHEMA_FILES
        );
        for (name, text) in &first {
            assert!(text.ends_with("}\n"), "{name}");
        }
    }

    #[test]
    fn schema_write_creates_every_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("out");
        let written = write_schema_files(&target).expect("write");
        assert_eq!(written.len(), SCHEMA_FILES.len());
        for (path, name) in written.iter().zip(SCHEMA_FILES) {
            assert_eq!(path.file_name().and_then(|n| n.to_str()), Some(name));
            let text = std::fs::read_to_string(path).expect("read");
            let _: Value = serde_json::from_str(&text).expect("valid JSON");
        }
    }
}
