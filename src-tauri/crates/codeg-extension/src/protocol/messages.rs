//! The params and results of the protocol's own methods: the handshake and
//! everything the host sends the extension (plan §4). What the extension
//! sends the host is the host API ([`crate::api`]).

use std::borrow::Cow;
use std::fmt;

use schemars::{json_schema, JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::api::ApiVersion;
use crate::capability::{Capability, EventName, HookEvent};
use crate::contrib::{NavBadgeUpdate, StatusBarItemUpdate};
use crate::hooks::{
    ConversationCreateOutput, HostToolBeforeOutput, PermissionRequestOutput, PromptBeforeOutput,
    SessionOpenOutput, WorkspaceOpenOutput, WorktreeCreateOutput,
};
use crate::ids::{ActivationId, ExtensionId, InstanceId};
use crate::platform_key::PlatformKey;
use crate::runtime::RunMode;
use crate::settings::SettingKey;

// ---------------------------------------------------------------------------
// Handshake
// ---------------------------------------------------------------------------

/// Params of `initialize`, the first message the host sends.
///
/// In `migrate` mode the process is started only to migrate settings:
/// `settings` holds no secret values (`setSecretKeys` lists the secret
/// settings that have one; `secretSettingKeys` lists every secret field of
/// the new settings schema), the only request that follows is
/// `settings/migrate`, and the only host methods it may call are `log` and
/// `settings/get`.
// `Debug` prints setting keys only: in normal mode the values include
// secrets.
#[derive(Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct InitializeParams {
    /// The host API version Codeg speaks.
    pub api: ApiVersion,
    /// Codeg's version.
    pub codeg_version: String,
    /// The extension being started.
    pub extension: InitializeExtension,
    /// The capabilities the user granted.
    pub granted_capabilities: Vec<Capability>,
    /// The extension's settings, by key.
    pub settings: Map<String, Value>,
    /// In `migrate` mode: the keys of secret settings that have a value
    /// (their values are not sent).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub set_secret_keys: Vec<String>,
    /// In `migrate` mode: the keys of every secret field of the new settings
    /// schema, whether or not it has a value, so the extension can refuse a
    /// migration result that carries one. Omitted when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secret_setting_keys: Vec<SettingKey>,
    /// Codeg's interface language, e.g. `zh-CN`.
    pub locale: String,
    /// The platform the backend runs on.
    pub platform: PlatformKey,
    /// `normal`, or `migrate` for a settings migration run.
    pub mode: RunMode,
}

impl fmt::Debug for InitializeParams {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InitializeParams")
            .field("api", &self.api)
            .field("codeg_version", &self.codeg_version)
            .field("extension", &self.extension)
            .field("granted_capabilities", &self.granted_capabilities)
            .field("setting_keys", &self.settings.keys().collect::<Vec<_>>())
            .field("set_secret_keys", &self.set_secret_keys)
            .field("secret_setting_keys", &self.secret_setting_keys)
            .field("locale", &self.locale)
            .field("platform", &self.platform)
            .field("mode", &self.mode)
            .finish()
    }
}

/// The extension a process is started for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct InitializeExtension {
    /// The manifest `id`.
    pub id: ExtensionId,
    /// Which copy runs: the `id`, or `dev:<id>` for a linked development
    /// folder.
    pub instance: InstanceId,
    /// This activation's id; it changes on every enable, reload and update.
    pub activation: ActivationId,
    /// The extension's title in Codeg's interface language.
    pub name: String,
    /// The manifest `version`.
    pub version: String,
    /// The extension's own data directory (absolute); it survives updates and
    /// is deleted on uninstall.
    pub data_dir: String,
}

/// Result of `initialize`: what the process handles, and the status bar and
/// navigation badge values to show right away.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct InitializeResult {
    /// What the process has handlers for. Ignored in `migrate` mode.
    pub handlers: Handlers,
    /// Initial values of status bar items declared in the manifest.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub status_bar: Vec<StatusBarItemUpdate>,
    /// Initial value of the navigation badge.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nav_badges: Vec<NavBadgeUpdate>,
    /// API 1.4: the process tags every host API call made while one of its
    /// hook handlers runs with that `hook/run`'s id (the request's `hookRun`
    /// member). Codeg then applies the hook rule to a call only while the
    /// `hook/run` it names is unanswered. Absent or `false` (an older SDK):
    /// every call is held to the rule while any `hook/run` sent to the
    /// process is unanswered.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub hook_scoped_calls: bool,
}

/// What a process has handlers for. Each list holds ids its manifest
/// declares; Codeg only sends a process what it declared and has a handler
/// for.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct Handlers {
    /// Command ids it handles (`command/invoke`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commands: Vec<String>,
    /// Panel ids whose requests it handles (`panel/request`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub panels: Vec<String>,
    /// Hooks it handles (`hook/run`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hooks: Vec<HookEvent>,
    /// Events it wants (`event/deliver`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<EventName>,
    /// Model tool ids it handles (`tool/call`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
}

// ---------------------------------------------------------------------------
// Host → extension requests
// ---------------------------------------------------------------------------

/// Params of `command/invoke`: run one of the extension's commands (from the
/// command palette, its keybinding, a status bar item or `codeg-cli`). The
/// result is passed back to the caller as is; the palette ignores it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct CommandInvokeParams {
    /// The command's `id` in the manifest.
    pub id: String,
    /// Arguments, when the caller passed any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub args: Option<Value>,
}

/// Params of `panel/request`: a panel (a declarative panel's action, an
/// iframe panel's `codeg.request`) asks the process for something. The result
/// goes back to the panel as is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PanelRequestParams {
    /// The panel's `id` in the manifest.
    pub panel: String,
    /// The request's name, chosen by the extension.
    pub name: String,
    /// The request's input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    /// Where the panel is shown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<PanelContext>,
}

/// Where a panel is shown when it makes a request: the window's folder and
/// conversation. A declarative panel also reads it from its state at
/// `/codeg/context` (both keys always there, `null` when absent), which
/// Codeg replaces with a new object each time the folder or conversation
/// changes while the panel is on screen, so a `watch` on it runs when the
/// panel appears and on each switch.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct PanelContext {
    /// The workspace folder the window shows, if any. In chat mode (a
    /// conversation without a workspace folder) there is none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub folder_id: Option<String>,
    /// The conversation the window shows, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
}

/// Params of `tool/call`: an agent calls one of the extension's model tools.
///
/// A string result is given to the agent as text; an object result as its
/// JSON text plus structured content.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallParams {
    /// The tool's `id` in the manifest.
    pub tool: String,
    /// The input the agent sent; it matches the tool's declared input
    /// schema.
    pub input: Value,
    /// The calling agent's conversation, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
}

/// Params of `locale/changed`: Codeg's interface language changed since the
/// process was told it (`initialize.locale`, or an earlier `locale/changed`).
/// Sent only in `normal` mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct LocaleChangedParams {
    /// The interface language now, spelled as `initialize.locale` is
    /// (`zh-CN`).
    pub locale: String,
}

/// Params of `settings/migrate`: turn settings written under an older
/// settings version into the current one. Sent only in `migrate` mode.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SettingsMigrateParams {
    /// The settings version `value` was written under.
    pub from_version: u32,
    /// The kept values, without any secret setting.
    pub value: Map<String, Value>,
    /// The keys of secret settings that have a value. Secret values are never
    /// migrated: they stay as they are.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub set_secret_keys: Vec<String>,
}

/// Result of `settings/migrate`: the migrated values. They must pass the new
/// settings schema and must not contain any secret setting, or the migration
/// fails and the old values stay.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct SettingsMigrateResult {
    /// The settings under the new version, by key.
    pub value: Map<String, Value>,
}

/// Params of `contrib/request`: the single entry point of the second phase's
/// UI mount points (slash commands, attachment sources, tool renderers, …).
/// The result is checked against the mount point's own schema.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "camelCase")]
pub struct ContribRequestParams {
    /// The mount point, e.g. `slashCommand`.
    pub kind: String,
    /// The contribution's `id` in the manifest.
    pub id: String,
    /// The request's input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
}

// ---------------------------------------------------------------------------
// Hook results
// ---------------------------------------------------------------------------

/// One extension's answer to `hook/run`, read according to the hook it was
/// asked (the request's `event`). Host-side only: on the wire the result is
/// the hook's output object itself.
#[derive(Debug, Clone, PartialEq)]
pub enum HookOutput {
    /// The answer to `session.open.before`.
    SessionOpenBefore(SessionOpenOutput),
    /// The answer to `prompt.before`.
    PromptBefore(PromptBeforeOutput),
    /// The answer to `permission.request`.
    PermissionRequest(PermissionRequestOutput),
    /// The answer to `hostTool.before`.
    HostToolBefore(HostToolBeforeOutput),
    /// The answer to `worktree.create.before` (phase two).
    WorktreeCreateBefore(WorktreeCreateOutput),
    /// The answer to `workspace.open.before` (phase two).
    WorkspaceOpenBefore(WorkspaceOpenOutput),
    /// The answer to `conversation.create.before` (phase two).
    ConversationCreateBefore(ConversationCreateOutput),
}

impl HookOutput {
    /// Reads the `result` of a `hook/run` request for `event`. `null` (a
    /// handler that returned nothing) reads as `{}`: no change.
    ///
    /// # Errors
    ///
    /// serde's error when the result does not match the hook's output type;
    /// the hook chain treats it as an invalid result.
    pub fn decode(event: HookEvent, result: Value) -> Result<HookOutput, serde_json::Error> {
        let result = match result {
            Value::Null => Value::Object(Map::new()),
            other => other,
        };
        Ok(match event {
            HookEvent::SessionOpenBefore => {
                HookOutput::SessionOpenBefore(serde_json::from_value(result)?)
            }
            HookEvent::PromptBefore => HookOutput::PromptBefore(serde_json::from_value(result)?),
            HookEvent::PermissionRequest => {
                HookOutput::PermissionRequest(serde_json::from_value(result)?)
            }
            HookEvent::HostToolBefore => {
                HookOutput::HostToolBefore(serde_json::from_value(result)?)
            }
            HookEvent::WorktreeCreateBefore => {
                HookOutput::WorktreeCreateBefore(serde_json::from_value(result)?)
            }
            HookEvent::WorkspaceOpenBefore => {
                HookOutput::WorkspaceOpenBefore(serde_json::from_value(result)?)
            }
            HookEvent::ConversationCreateBefore => {
                HookOutput::ConversationCreateBefore(serde_json::from_value(result)?)
            }
        })
    }

    /// The hook this answers.
    pub fn event(&self) -> HookEvent {
        match self {
            HookOutput::SessionOpenBefore(_) => HookEvent::SessionOpenBefore,
            HookOutput::PromptBefore(_) => HookEvent::PromptBefore,
            HookOutput::PermissionRequest(_) => HookEvent::PermissionRequest,
            HookOutput::HostToolBefore(_) => HookEvent::HostToolBefore,
            HookOutput::WorktreeCreateBefore(_) => HookEvent::WorktreeCreateBefore,
            HookOutput::WorkspaceOpenBefore(_) => HookEvent::WorkspaceOpenBefore,
            HookOutput::ConversationCreateBefore(_) => HookEvent::ConversationCreateBefore,
        }
    }
}

impl JsonSchema for HookOutput {
    fn schema_name() -> Cow<'static, str> {
        Cow::Borrowed("HookOutput")
    }

    fn schema_id() -> Cow<'static, str> {
        Cow::Borrowed(concat!(module_path!(), "::HookOutput"))
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let session = generator.subschema_for::<SessionOpenOutput>();
        let prompt = generator.subschema_for::<PromptBeforeOutput>();
        let permission = generator.subschema_for::<PermissionRequestOutput>();
        let host_tool = generator.subschema_for::<HostToolBeforeOutput>();
        let worktree = generator.subschema_for::<WorktreeCreateOutput>();
        let workspace = generator.subschema_for::<WorkspaceOpenOutput>();
        let conversation = generator.subschema_for::<ConversationCreateOutput>();
        json_schema!({
            "description": "The answer to `hook/run`: the output type of the hook named by the request's `event` (session.open.before: SessionOpenOutput, prompt.before: PromptBeforeOutput, permission.request: PermissionRequestOutput, hostTool.before: HostToolBeforeOutput, worktree.create.before: WorktreeCreateOutput, workspace.open.before: WorkspaceOpenOutput, conversation.create.before: ConversationCreateOutput). `null` or `{}` changes nothing.",
            "anyOf": [session, prompt, permission, host_tool, worktree, workspace, conversation, { "type": "null" }]
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hooks::{HookPayload, PermissionDecision};
    use serde_json::json;

    fn initialize() -> InitializeParams {
        let mut settings = Map::new();
        settings.insert("team".to_owned(), json!("a"));
        settings.insert("token".to_owned(), json!("s3cret"));
        InitializeParams {
            // A 1.0 host: the wire form below is the phase-one sample's.
            api: ApiVersion::new(1, 0),
            codeg_version: "0.53.0".to_owned(),
            extension: InitializeExtension {
                id: "acme.jira".parse().expect("valid id"),
                instance: "dev:acme.jira".parse().expect("valid instance"),
                activation: ActivationId::new("a1").expect("valid activation"),
                name: "Jira".to_owned(),
                version: "1.2.0".to_owned(),
                data_dir: "/data/extensions-dev/data/dev/acme.jira".to_owned(),
            },
            granted_capabilities: vec![Capability::ConversationsRead, Capability::HooksPrompt],
            settings,
            set_secret_keys: Vec::new(),
            secret_setting_keys: Vec::new(),
            locale: "zh-CN".to_owned(),
            platform: PlatformKey::DarwinAarch64,
            mode: RunMode::Normal,
        }
    }

    #[test]
    fn protocol_initialize_wire_form() {
        let params = initialize();
        let wire = serde_json::to_value(&params).expect("serialize");
        assert_eq!(
            wire,
            json!({
                "api": { "major": 1, "minor": 0 },
                "codegVersion": "0.53.0",
                "extension": {
                    "id": "acme.jira",
                    "instance": "dev:acme.jira",
                    "activation": "a1",
                    "name": "Jira",
                    "version": "1.2.0",
                    "dataDir": "/data/extensions-dev/data/dev/acme.jira"
                },
                "grantedCapabilities": ["conversations:read", "hooks:prompt"],
                "settings": { "team": "a", "token": "s3cret" },
                "locale": "zh-CN",
                "platform": "darwin-aarch64",
                "mode": "normal"
            })
        );
        let back: InitializeParams = serde_json::from_value(wire).expect("deserialize");
        assert_eq!(back, params);
        let shown = format!("{params:?}");
        assert!(shown.contains("token"));
        assert!(!shown.contains("s3cret"));
    }

    #[test]
    fn protocol_initialize_migrate_lists_secret_setting_keys() {
        let mut params = initialize();
        params.mode = RunMode::Migrate;
        params.settings.remove("token");
        params.set_secret_keys = vec!["token".to_owned()];
        params.secret_setting_keys = vec![
            SettingKey::new("token").expect("valid key"),
            SettingKey::new("webhook").expect("valid key"),
        ];
        let wire = serde_json::to_value(&params).expect("serialize");
        assert_eq!(wire["setSecretKeys"], json!(["token"]));
        assert_eq!(wire["secretSettingKeys"], json!(["token", "webhook"]));
        let back: InitializeParams = serde_json::from_value(wire).expect("deserialize");
        assert_eq!(back, params);

        // Normal mode leaves both lists out.
        let normal = serde_json::to_value(initialize()).expect("serialize");
        assert!(normal.get("secretSettingKeys").is_none());
        assert!(normal.get("setSecretKeys").is_none());
    }

    #[test]
    fn protocol_initialize_result_reads_handlers_and_initial_ui() {
        let result: InitializeResult = serde_json::from_value(json!({
            "handlers": {
                "commands": ["sync"],
                "panels": ["board"],
                "hooks": ["prompt.before", "permission.request"],
                "events": ["turn.completed"],
                "tools": ["search-issues"]
            },
            "statusBar": [{ "id": "count", "text": "3" }],
            "navBadges": [{ "panel": "board", "count": 2 }]
        }))
        .expect("deserialize");
        assert_eq!(result.handlers.commands, ["sync"]);
        assert_eq!(
            result.handlers.hooks,
            [HookEvent::PromptBefore, HookEvent::PermissionRequest]
        );
        assert_eq!(result.handlers.events, [EventName::TurnCompleted]);
        assert_eq!(result.status_bar.len(), 1);
        assert_eq!(result.nav_badges.len(), 1);

        let minimal: InitializeResult =
            serde_json::from_value(json!({ "handlers": {} })).expect("deserialize");
        assert_eq!(minimal, InitializeResult::default());
        assert_eq!(
            serde_json::to_value(&minimal).expect("serialize"),
            json!({ "handlers": {} })
        );
        assert!(!minimal.hook_scoped_calls);

        let scoped: InitializeResult =
            serde_json::from_value(json!({ "handlers": {}, "hookScopedCalls": true }))
                .expect("deserialize");
        assert!(scoped.hook_scoped_calls);
        assert_eq!(
            serde_json::to_value(&scoped).expect("serialize")["hookScopedCalls"],
            json!(true)
        );
    }

    #[test]
    fn protocol_hook_output_decodes_per_event() {
        let permission = HookOutput::decode(
            HookEvent::PermissionRequest,
            json!({ "decision": "reject_once", "reason": "rm -rf" }),
        )
        .expect("decode");
        match &permission {
            HookOutput::PermissionRequest(output) => {
                assert_eq!(output.decision, PermissionDecision::RejectOnce);
                assert_eq!(output.reason.as_deref(), Some("rm -rf"));
            }
            other => panic!("unexpected {other:?}"),
        }
        assert_eq!(permission.event(), HookEvent::PermissionRequest);

        // A handler that returned nothing changes nothing.
        for event in HookEvent::ALL.iter().copied() {
            let output = HookOutput::decode(event, Value::Null).expect("null");
            assert_eq!(output.event(), event);
        }
        assert_eq!(
            HookOutput::decode(HookEvent::PromptBefore, Value::Null).expect("null"),
            HookOutput::PromptBefore(PromptBeforeOutput::default())
        );
        assert!(HookOutput::decode(HookEvent::PromptBefore, json!({ "replace": 5 })).is_err());
    }

    #[test]
    fn protocol_hook_run_params_are_the_hook_payload() {
        let params: HookPayload = serde_json::from_value(json!({
            "event": "hostTool.before",
            "payload": {
                "agent": "codex",
                "tool": { "kind": "writeFile", "path": "/repo/a.txt" }
            }
        }))
        .expect("deserialize");
        assert_eq!(params.event(), HookEvent::HostToolBefore);
    }

    #[test]
    fn protocol_host_request_params_wire_forms() {
        let panel = PanelRequestParams {
            panel: "board".to_owned(),
            name: "moveIssue".to_owned(),
            input: Some(json!({ "key": "PROJ-1", "to": "done" })),
            context: Some(PanelContext {
                folder_id: Some("3".to_owned()),
                conversation_id: None,
            }),
        };
        assert_eq!(
            serde_json::to_value(&panel).expect("serialize"),
            json!({
                "panel": "board",
                "name": "moveIssue",
                "input": { "key": "PROJ-1", "to": "done" },
                "context": { "folderId": "3" }
            })
        );
        let tool: ToolCallParams = serde_json::from_value(json!({
            "tool": "search-issues",
            "input": { "query": "login" },
            "conversationId": "12"
        }))
        .expect("deserialize");
        assert_eq!(tool.conversation_id.as_deref(), Some("12"));
        let migrate: SettingsMigrateParams = serde_json::from_value(json!({
            "fromVersion": 1,
            "value": { "team": "a" },
            "setSecretKeys": ["token"]
        }))
        .expect("deserialize");
        assert_eq!(migrate.from_version, 1);
        assert_eq!(migrate.set_secret_keys, ["token"]);
        let contrib: ContribRequestParams =
            serde_json::from_value(json!({ "kind": "slashCommand", "id": "issue" }))
                .expect("deserialize");
        assert_eq!(contrib.input, None);
    }
}
