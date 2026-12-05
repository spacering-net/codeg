use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::common::{
    deserialize_id, deserialize_non_empty, deserialize_optional_non_empty, invalid, valid_id,
    valid_label, PluginUiAction, MAX_CONTRIBUTIONS, MAX_MANIFEST_BYTES,
};
use super::{lifecycle, schema, settings, storage::safe_plugin_dir_name};
use crate::app_error::AppCommandError;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Manifest {
    pub(super) api_version: u32,
    #[serde(deserialize_with = "deserialize_id")]
    pub(super) id: String,
    #[serde(deserialize_with = "deserialize_non_empty")]
    name: String,
    pub(super) version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) server: Option<ServerModule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) client: Option<ClientModule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) settings: Option<settings::Definition>,
    contributes: Contributions,
}

pub(super) type RpcContracts = BTreeMap<String, Arc<schema::RpcContract>>;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ServerModule {
    pub entry: String,
    methods: Vec<ServerMethod>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    rpc: BTreeMap<String, schema::RpcDefinition>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(untagged)]
enum ServerMethod {
    Named(String),
    Typed(schema::TypedMethod),
}

impl ServerMethod {
    fn name(&self) -> &str {
        match self {
            Self::Named(name) => name,
            Self::Typed(method) => &method.method,
        }
    }
}

impl ServerModule {
    pub fn has_method(&self, method: &str) -> bool {
        self.methods
            .iter()
            .any(|registered| registered.name() == method)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ClientModule {
    pub entry: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    surfaces: Vec<ClientSurface>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Contributions {
    #[serde(default)]
    workspace_panels: Vec<WorkspacePanel>,
    #[serde(default)]
    commands: Vec<PluginCommand>,
    #[serde(default)]
    hooks: Vec<Hook>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    settings_panel: Option<SettingsPanel>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    lifecycle_hooks: Vec<lifecycle::Registration>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    client_surfaces: Vec<ClientSurface>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
struct ClientSurface {
    id: String,
    title: String,
    slot: ClientSlot,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum ClientSlot {
    SessionHeader,
    Composer,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
struct SettingsPanel {
    id: String,
    title: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WorkspacePanel {
    #[serde(deserialize_with = "deserialize_id")]
    id: String,
    #[serde(deserialize_with = "deserialize_non_empty")]
    title: String,
    view: PanelView,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_non_empty",
        skip_serializing_if = "Option::is_none"
    )]
    text: Option<String>,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_non_empty",
        skip_serializing_if = "Option::is_none"
    )]
    method: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum PanelView {
    TurnActivity,
    Text,
    ServerText,
    Client,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PluginCommand {
    #[serde(deserialize_with = "deserialize_id")]
    id: String,
    #[serde(deserialize_with = "deserialize_non_empty")]
    title: String,
    action: PluginUiAction,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
struct Hook {
    event: HookEvent,
    action: HookAction,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
enum HookEvent {
    #[serde(rename = "session.turnCompleted")]
    TurnCompleted,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum HookAction {
    RecordTurnActivity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum PluginRiskLevel {
    #[default]
    Standard,
    Elevated,
    Native,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LifecycleHookSummary {
    pub event: String,
    pub blocking: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpProviderCapabilitySummary {
    pub id: String,
    pub name: String,
    pub distribution: String,
    pub spec_summary: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env_keys: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PluginCapabilitySummary {
    #[serde(default)]
    pub risk_level: PluginRiskLevel,
    #[serde(default)]
    pub has_server_runtime: bool,
    #[serde(default)]
    pub has_client_ui: bool,
    #[serde(default)]
    pub server_methods: Vec<String>,
    #[serde(default)]
    pub lifecycle_hooks: Vec<LifecycleHookSummary>,
    #[serde(default)]
    pub writable_file_panels: Vec<String>,
    #[serde(default)]
    pub model_tools: Vec<String>,
    #[serde(default)]
    pub acp_providers: Vec<AcpProviderCapabilitySummary>,
    #[serde(default)]
    pub services_provided: Vec<String>,
    #[serde(default)]
    pub services_required: Vec<String>,
}

impl Manifest {
    pub(super) fn parse(text: &str) -> Result<Self, AppCommandError> {
        if text.len() > MAX_MANIFEST_BYTES {
            return Err(invalid("Plugin manifest exceeds 64 KiB"));
        }
        let manifest: Self = serde_json::from_str(text)
            .map_err(|error| invalid(format!("Invalid plugin manifest: {error}")))?;
        manifest.validate().map_err(invalid)?;
        Ok(manifest)
    }

    pub fn validate(&self) -> Result<(), String> {
        let bundled = self.server.is_some() || self.client.is_some();
        if !matches!((self.api_version, bundled), (1, false) | (2, true)) {
            return Err(format!(
                "Unsupported plugin API version: {}",
                self.api_version
            ));
        }
        if !valid_id(&self.id)
            || !valid_label(&self.name)
            || (bundled && safe_plugin_dir_name(&self.id).is_none())
        {
            return Err("Invalid plugin ID or name".to_owned());
        }
        if self.version.len() > 128 || semver::Version::parse(&self.version).is_err() {
            return Err("Invalid plugin version. Use semantic versioning.".to_owned());
        }
        if let Some(server) = &self.server {
            let mut methods = BTreeSet::new();
            if !server.entry.strip_suffix(".mjs").is_some_and(valid_id)
                || (server.methods.is_empty() && self.contributes.lifecycle_hooks.is_empty())
                || server.methods.len() > MAX_CONTRIBUTIONS
                || !server.methods.iter().all(|method| {
                    let method = method.name();
                    valid_id(method)
                        && method != settings::MIGRATION_METHOD
                        && self
                            .settings
                            .as_ref()
                            .is_none_or(|settings| !settings.is_migration_method(method))
                        && methods.insert(method)
                })
            {
                return Err(
                    "Provide a root .mjs file and up to 16 unique plugin methods".to_owned(),
                );
            }
            if server
                .rpc
                .keys()
                .any(|method| !methods.contains(method.as_str()))
            {
                return Err("RPC contracts must name declared server methods".to_owned());
            }
        }
        if let Some(definition) = &self.settings {
            if !bundled || (definition.has_migrations() && self.server.is_none()) {
                return Err(
                    "Plugin settings need a module and executable migrations need a server entry"
                        .to_owned(),
                );
            }
            definition.validate().map_err(|error| error.to_string())?;
        }
        if self
            .client
            .as_ref()
            .is_some_and(|client| !client.entry.strip_suffix(".html").is_some_and(valid_id))
        {
            return Err("Provide a root .html file for the plugin client entry".to_owned());
        }
        let Contributions {
            workspace_panels,
            commands,
            hooks,
            settings_panel,
            lifecycle_hooks,
            client_surfaces,
        } = &self.contributes;
        if (!bundled && workspace_panels.is_empty())
            || workspace_panels.len() > MAX_CONTRIBUTIONS
            || commands.len() > MAX_CONTRIBUTIONS
            || hooks.len() > 1
        {
            return Err(
                "Provide 1 to 16 panels, up to 16 commands and up to one turn hook".to_owned(),
            );
        }
        let mut panels = BTreeSet::new();
        for panel in workspace_panels {
            if !valid_id(&panel.id) || !valid_label(&panel.title) || !panels.insert(&panel.id) {
                return Err("Invalid or duplicate workspace panel".to_owned());
            }
            match (&panel.view, &panel.text, &panel.method) {
                (PanelView::TurnActivity, None, None) if !hooks.is_empty() => {}
                (PanelView::Text, Some(text), None) if !text.trim().is_empty() && text.len() <= 4096 => {}
                (PanelView::ServerText, None, Some(method)) if self.server.as_ref().is_some_and(|server| server.has_method(method)) => {}
                (PanelView::Client, None, None) if self.client.is_some() => {}
                _ => return Err("Invalid panel data. Provide text, a turn hook, a registered server method or a client entry for the selected view.".to_owned()),
            }
        }
        let mut command_ids = BTreeSet::new();
        for command in commands {
            let PluginUiAction::OpenWorkspacePanel { panel_id } = &command.action;
            if !valid_id(&command.id)
                || !valid_label(&command.title)
                || !command_ids.insert(&command.id)
                || !panels.contains(panel_id)
            {
                return Err("Invalid or duplicate command, or unknown target panel".to_owned());
            }
        }
        if let Some(panel) = settings_panel {
            if self.client.is_none() || !valid_id(&panel.id) || !valid_label(&panel.title) {
                return Err(
                    "A plugin settings panel needs a valid ID, title and client entry".to_owned(),
                );
            }
        }
        let client_surfaces: Vec<_> = client_surfaces
            .iter()
            .chain(self.client.iter().flat_map(|client| &client.surfaces))
            .collect();
        if !client_surfaces.is_empty() {
            let mut surface_ids = BTreeSet::new();
            if self.client.is_none()
                || client_surfaces.len() > MAX_CONTRIBUTIONS
                || client_surfaces.iter().any(|surface| {
                    !valid_id(&surface.id)
                        || !valid_label(&surface.title)
                        || !surface_ids.insert(&surface.id)
                })
            {
                return Err(
                    "Client surfaces need a client entry, unique IDs, and valid titles".to_owned(),
                );
            }
        }
        lifecycle::validate(lifecycle_hooks, self.server.as_ref())?;
        if self.settings.as_ref().is_some_and(|settings| {
            lifecycle_hooks
                .iter()
                .any(|hook| settings.is_migration_method(&hook.method))
        }) {
            return Err("Settings migration methods cannot register lifecycle hooks".into());
        }
        Ok(())
    }

    pub fn capability_summary(&self) -> PluginCapabilitySummary {
        let mut lifecycle_hooks: Vec<_> = self
            .contributes
            .hooks
            .iter()
            .map(|hook| match hook.event {
                HookEvent::TurnCompleted => LifecycleHookSummary {
                    event: "session.turnCompleted".into(),
                    blocking: false,
                },
            })
            .chain(
                self.lifecycle_hooks()
                    .iter()
                    .map(|hook| LifecycleHookSummary {
                        event: hook.event.name().into(),
                        blocking: hook.event.blocking(),
                    }),
            )
            .collect();
        lifecycle_hooks.sort_by(|a, b| a.event.cmp(&b.event));
        let mut server_methods: Vec<_> = self
            .server
            .iter()
            .flat_map(|server| &server.methods)
            .map(|method| method.name().to_owned())
            .collect();
        server_methods.sort();
        let has_server_runtime = self.server.is_some();
        let has_client_ui = self.client.is_some();
        PluginCapabilitySummary {
            risk_level: if has_server_runtime || has_client_ui || !lifecycle_hooks.is_empty() {
                PluginRiskLevel::Elevated
            } else {
                PluginRiskLevel::Standard
            },
            has_server_runtime,
            has_client_ui,
            server_methods,
            lifecycle_hooks,
            ..Default::default()
        }
    }

    pub fn capability_changed(&self, next: &Self) -> bool {
        self.capability_summary() != next.capability_summary()
            || self.server != next.server
            || self.client != next.client
            || self.settings != next.settings
            || self.contributes.lifecycle_hooks != next.contributes.lifecycle_hooks
            || self.contributes.client_surfaces != next.contributes.client_surfaces
            || self.contributes.settings_panel != next.contributes.settings_panel
    }

    pub(super) fn lifecycle_hooks(&self) -> &[lifecycle::Registration] {
        &self.contributes.lifecycle_hooks
    }

    pub(super) fn compile_rpc(&self) -> Result<RpcContracts, AppCommandError> {
        let Some(server) = &self.server else {
            return Ok(RpcContracts::new());
        };
        let mut contracts = RpcContracts::new();
        for (method, contract) in &server.rpc {
            contracts.insert(
                method.clone(),
                Arc::new(contract.compile().map_err(invalid)?),
            );
        }
        for method in &server.methods {
            if let ServerMethod::Typed(method) = method {
                if contracts.contains_key(&method.method) {
                    return Err(invalid("Duplicate plugin RPC contract"));
                }
                contracts.insert(
                    method.method.clone(),
                    Arc::new(method.contract().map_err(invalid)?),
                );
            }
        }
        Ok(contracts)
    }

    pub(super) fn records_turn_activity(&self) -> bool {
        self.contributes.hooks.iter().any(|hook| {
            matches!(
                (&hook.event, &hook.action),
                (HookEvent::TurnCompleted, HookAction::RecordTurnActivity)
            )
        })
    }
}
