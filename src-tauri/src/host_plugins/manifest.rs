use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::attachments::{self, AttachmentSource};
use super::commands_contrib::{self, HeaderAction, PluginCommand, SlashCommand};
use super::common::{
    deserialize_id, deserialize_non_empty, deserialize_optional_non_empty, invalid, valid_id,
    PluginUiAction, UiActionTargets, MAX_CONTRIBUTIONS, MAX_MANIFEST_BYTES,
};
use super::composer_pills::{self, ComposerPill, InputActivity, SessionAction};
use super::model_tools::{self, Declaration as ModelTool};
use super::text::{LocalizedText, Translations};
use super::{
    lifecycle, new_workspace, providers, schema, services, settings, storage::safe_plugin_dir_name,
    theme, timeline, timeline_transform, usage,
};
use crate::app_error::AppCommandError;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Manifest {
    #[schemars(range(min = 1, max = 2))]
    pub(super) api_version: u32,
    #[serde(deserialize_with = "deserialize_id")]
    pub(super) id: String,
    #[serde(deserialize_with = "deserialize_non_empty")]
    name: String,
    #[serde(default, skip_serializing_if = "Translations::is_empty")]
    name_translations: Translations,
    pub(super) version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) server: Option<ServerModule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) client: Option<ClientModule>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) settings: Option<settings::Definition>,
    #[serde(
        default,
        deserialize_with = "super::common::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(super) services: Option<services::Services>,
    #[serde(
        default,
        deserialize_with = "super::common::present",
        skip_serializing_if = "Option::is_none"
    )]
    pub(super) events: Option<services::EventsManifest>,
    contributes: Contributions,
}

pub(super) type RpcContracts = BTreeMap<String, Arc<schema::RpcContract>>;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ServerModule {
    pub entry: String,
    methods: Vec<ServerMethod>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    rpc: BTreeMap<String, schema::RpcDefinition>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema)]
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
    pub(super) fn method_input_schema(&self, method: &str) -> Option<&serde_json::Value> {
        self.rpc
            .get(method)
            .map(schema::RpcDefinition::input_schema)
            .or_else(|| {
                self.methods.iter().find_map(|registered| match registered {
                    ServerMethod::Typed(typed) if typed.method == method => {
                        typed.input_schema.as_ref()
                    }
                    _ => None,
                })
            })
    }

    pub fn has_method(&self, method: &str) -> bool {
        self.methods
            .iter()
            .any(|registered| registered.name() == method)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub(super) struct ClientModule {
    pub entry: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    surfaces: Vec<ClientSurface>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Contributions {
    #[serde(default)]
    workspace_panels: Vec<WorkspacePanel>,
    #[serde(default)]
    commands: Vec<PluginCommand>,
    #[serde(default)]
    hooks: Vec<Hook>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    settings_panel: Option<HostPanel>,
    #[serde(
        default,
        alias = "detailPanel",
        skip_serializing_if = "Option::is_none"
    )]
    plugin_detail: Option<HostPanel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    activation_panel: Option<HostPanel>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    lifecycle_hooks: Vec<lifecycle::Registration>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    client_surfaces: Vec<ClientSurface>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    themes: Vec<theme::Theme>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    screens: Vec<HostPanel>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    sidebar_items: Vec<SidebarItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    sidebar_views: Vec<HostPanel>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    file_panels: Vec<FilePanel>,
    #[serde(
        default,
        alias = "workspaceRowBadges",
        skip_serializing_if = "Vec::is_empty"
    )]
    workspace_badges: Vec<WorkspaceBadge>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    usage_sources: Vec<usage::UsageSource>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    new_workspace_items: Vec<new_workspace::NewWorkspaceItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    slash_commands: Vec<SlashCommand>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    header_actions: Vec<HeaderAction>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    attachment_sources: Vec<AttachmentSource>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    composer_pills: Vec<ComposerPill>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    session_actions: Vec<SessionAction>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    input_activities: Vec<InputActivity>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    timeline_renderers: Vec<timeline::Renderer>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    timeline_transformers: Vec<timeline_transform::Transformer>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    model_tools: Vec<ModelTool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    acp_providers: Vec<providers::AcpProvider>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WorkspaceBadge {
    id: String,
    title: String,
    #[serde(default, skip_serializing_if = "Translations::is_empty")]
    title_translations: Translations,
    method: String,
}

impl Contributions {
    fn validate_client_panels(&self, has_client: bool) -> Result<(), String> {
        let mut sidebar_ids = BTreeSet::new();
        if !self.sidebar_views.is_empty()
            && (!has_client
                || self.sidebar_views.len() > MAX_CONTRIBUTIONS
                || self
                    .sidebar_views
                    .iter()
                    .any(|view| !view.is_valid() || !sidebar_ids.insert(&view.id)))
        {
            return Err("Sidebar views need a client entry, unique IDs and valid titles".into());
        }
        let mut file_panel_ids = BTreeSet::new();
        if !self.file_panels.is_empty()
            && (!has_client
                || self.file_panels.len() > MAX_CONTRIBUTIONS
                || self
                    .file_panels
                    .iter()
                    .any(|panel| !panel.is_valid() || !file_panel_ids.insert(&panel.id)))
        {
            return Err(
                "File panels need a client entry, unique IDs, valid titles and 1 to 16 unique file extensions"
                    .into(),
            );
        }
        Ok(())
    }

    fn writable_panels(&self) -> impl Iterator<Item = &FilePanel> {
        self.file_panels.iter().filter(|panel| panel.writable)
    }

    fn validate_navigation(&self, has_client: bool) -> Result<BTreeSet<&str>, String> {
        if (!self.screens.is_empty() || !self.sidebar_items.is_empty()) && !has_client {
            return Err("Plugin screens and sidebar items need a client entry".into());
        }
        let mut screen_ids = BTreeSet::new();
        if self.screens.len() > MAX_CONTRIBUTIONS
            || self
                .screens
                .iter()
                .any(|screen| !screen.is_valid() || !screen_ids.insert(screen.id.as_str()))
        {
            return Err("Provide up to 16 plugin screens with unique IDs and valid titles".into());
        }
        let mut sidebar_ids = BTreeSet::new();
        if self.sidebar_items.len() > MAX_CONTRIBUTIONS
            || self.sidebar_items.iter().any(|item| {
                !valid_id(&item.id)
                    || !LocalizedText::new(&item.title, &item.title_translations).valid_label()
                    || !sidebar_ids.insert(&item.id)
                    || !matches!(&item.action, PluginUiAction::OpenScreen { screen_id } if screen_ids.contains(screen_id.as_str()))
            })
        {
            return Err("Provide up to 16 sidebar items with unique IDs, valid titles and a screen from this plugin".into());
        }
        Ok(screen_ids)
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ClientSurface {
    id: String,
    title: String,
    #[serde(default, skip_serializing_if = "Translations::is_empty")]
    title_translations: Translations,
    slot: ClientSlot,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
enum ClientSlot {
    SessionHeader,
    Composer,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct HostPanel {
    id: String,
    title: String,
    #[serde(default, skip_serializing_if = "Translations::is_empty")]
    title_translations: Translations,
}

impl HostPanel {
    fn is_valid(&self) -> bool {
        valid_id(&self.id)
            && LocalizedText::new(&self.title, &self.title_translations).valid_label()
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct FilePanel {
    id: String,
    title: String,
    #[serde(default, skip_serializing_if = "Translations::is_empty")]
    title_translations: Translations,
    extensions: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    writable: bool,
}

impl FilePanel {
    fn is_valid(&self) -> bool {
        let mut extensions = BTreeSet::new();
        valid_id(&self.id)
            && LocalizedText::new(&self.title, &self.title_translations).valid_label()
            && (1..=MAX_CONTRIBUTIONS).contains(&self.extensions.len())
            && self.extensions.iter().all(|extension| {
                valid_file_panel_extension(extension) && extensions.insert(extension)
            })
    }
}

fn valid_file_panel_extension(extension: &str) -> bool {
    let mut bytes = extension.bytes();
    let is_alphanumeric = |byte: u8| byte.is_ascii_lowercase() || byte.is_ascii_digit();
    extension.len() <= 16
        && bytes.next().is_some_and(is_alphanumeric)
        && bytes.all(|byte| is_alphanumeric(byte) || matches!(byte, b'+' | b'-'))
}

fn is_false(value: &bool) -> bool {
    !value
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SidebarItem {
    id: String,
    title: String,
    #[serde(default, skip_serializing_if = "Translations::is_empty")]
    title_translations: Translations,
    placement: SidebarPlacement,
    #[serde(rename = "screenId", with = "sidebar_screen")]
    #[schemars(with = "String")]
    action: PluginUiAction,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
enum SidebarPlacement {
    Header,
    Footer,
}

// Sidebar declarations carry a screenId on the wire. The shared action is
// used internally so commands and sidebar items have the same target type.
mod sidebar_screen {
    use serde::{ser::Error, Deserializer, Serializer};

    use super::{deserialize_id, PluginUiAction};

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        input: D,
    ) -> Result<PluginUiAction, D::Error> {
        deserialize_id(input).map(|screen_id| PluginUiAction::OpenScreen { screen_id })
    }

    pub(super) fn serialize<S: Serializer>(
        action: &PluginUiAction,
        output: S,
    ) -> Result<S::Ok, S::Error> {
        match action {
            PluginUiAction::OpenScreen { screen_id } => output.serialize_str(screen_id),
            _ => Err(S::Error::custom(
                "A sidebar item must target a plugin screen",
            )),
        }
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WorkspacePanel {
    #[serde(deserialize_with = "deserialize_id")]
    id: String,
    #[serde(deserialize_with = "deserialize_non_empty")]
    title: String,
    #[serde(default, skip_serializing_if = "Translations::is_empty")]
    title_translations: Translations,
    view: PanelView,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_non_empty",
        skip_serializing_if = "Option::is_none"
    )]
    text: Option<String>,
    #[serde(default, skip_serializing_if = "Translations::is_empty")]
    text_translations: Translations,
    #[serde(
        default,
        deserialize_with = "deserialize_optional_non_empty",
        skip_serializing_if = "Option::is_none"
    )]
    method: Option<String>,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
enum PanelView {
    TurnActivity,
    Text,
    ServerText,
    Client,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
struct Hook {
    event: HookEvent,
    action: HookAction,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema)]
enum HookEvent {
    #[serde(rename = "session.turnCompleted")]
    TurnCompleted,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema)]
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
            || !LocalizedText::new(&self.name, &self.name_translations).valid_label()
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
            plugin_detail,
            activation_panel,
            lifecycle_hooks,
            client_surfaces,
            themes,
            workspace_badges,
            usage_sources,
            new_workspace_items,
            slash_commands,
            header_actions,
            attachment_sources,
            composer_pills,
            session_actions,
            input_activities,
            ..
        } = &self.contributes;
        if !bundled
            && workspace_panels.is_empty()
            && themes.is_empty()
            && new_workspace_items.is_empty()
            && composer_pills.is_empty()
            && session_actions.is_empty()
            && self.acp_providers().is_empty()
        {
            return Err(
                "A declarative plugin needs a workspace panel, theme, new workspace item, composer pill, session action or ACP provider".into(),
            );
        }
        if workspace_panels.len() > MAX_CONTRIBUTIONS
            || commands.len() > MAX_CONTRIBUTIONS
            || hooks.len() > 1
        {
            return Err("Provide up to 16 panels, 16 commands and one turn hook".to_owned());
        }
        let mut panels = BTreeSet::new();
        for panel in workspace_panels {
            if !valid_id(&panel.id)
                || !LocalizedText::new(&panel.title, &panel.title_translations).valid_label()
                || !panels.insert(panel.id.as_str())
            {
                return Err("Invalid or duplicate workspace panel".to_owned());
            }
            if !panel.text_translations.is_empty() && panel.view != PanelView::Text {
                return Err("Translations for workspace panel text need a static text view".into());
            }
            match (&panel.view, &panel.text, &panel.method) {
                (PanelView::TurnActivity, None, None) if !hooks.is_empty() => {}
                (PanelView::Text, Some(text), None) if LocalizedText::new(text, &panel.text_translations).is_valid(valid_panel_text) => {}
                (PanelView::ServerText, None, Some(method)) if self.server.as_ref().is_some_and(|server| server.has_method(method)) => {}
                (PanelView::Client, None, None) if self.client.is_some() => {}
                _ => return Err("Invalid panel data. Provide text, a turn hook, a registered server method or a client entry for the selected view.".to_owned()),
            }
        }
        let screens = self
            .contributes
            .validate_navigation(self.client.is_some())?;
        self.contributes
            .validate_client_panels(self.client.is_some())?;
        for (label, panel) in [
            ("settings panel", settings_panel),
            ("detail panel", plugin_detail),
            ("activation panel", activation_panel),
        ] {
            if let Some(panel) = panel {
                if self.client.is_none() || !panel.is_valid() {
                    return Err(format!(
                        "A plugin {label} needs a valid ID, title and client entry"
                    ));
                }
            }
        }
        let client_surfaces: Vec<_> = client_surfaces
            .iter()
            .chain(self.client.iter().flat_map(|client| &client.surfaces))
            .collect();
        let mut surface_ids = BTreeSet::new();
        if !client_surfaces.is_empty()
            && (self.client.is_none()
                || client_surfaces.len() > MAX_CONTRIBUTIONS
                || client_surfaces.iter().any(|surface| {
                    !valid_id(&surface.id)
                        || !LocalizedText::new(&surface.title, &surface.title_translations)
                            .valid_label()
                        || !surface_ids.insert(surface.id.as_str())
                }))
        {
            return Err(
                "Client surfaces need a client entry, unique IDs, and valid titles".to_owned(),
            );
        }
        let mut badge_ids = BTreeSet::new();
        if workspace_badges.len() > MAX_CONTRIBUTIONS
            || workspace_badges.iter().any(|badge| {
                !valid_id(&badge.id)
                    || !LocalizedText::new(&badge.title, &badge.title_translations).valid_label()
                    || !badge_ids.insert(&badge.id)
                    || !self
                        .server
                        .as_ref()
                        .is_some_and(|server| server.has_method(&badge.method))
            })
        {
            return Err("Provide up to 16 workspace badges with unique IDs, valid titles and a declared server method".into());
        }
        let targets = UiActionTargets {
            workspace_panels: panels,
            screens,
            client_surfaces: surface_ids,
            server: self.server.as_ref(),
        };
        commands_contrib::validate_commands(commands, &targets)?;
        commands_contrib::validate_header_actions(header_actions, &targets)?;
        commands_contrib::validate_slash_commands(slash_commands, targets.server)?;
        attachments::validate(attachment_sources, targets.server)?;
        composer_pills::validate(composer_pills, session_actions, input_activities, &targets)?;
        usage::validate_sources(usage_sources, self.server.as_ref())?;
        new_workspace::validate(new_workspace_items, self.server.as_ref())?;
        theme::validate(themes)?;
        model_tools::validate(self.model_tools(), self.server.as_ref())?;
        providers::validate(self.acp_providers(), &self.version)?;
        services::validate_manifest(self)?;
        let renderers = self.compile_timeline_renderers()?;
        timeline_transform::validate(self, &renderers)?;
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
        // Badges, usage sources and dynamic workspace controls use declared server methods.
        let has_server_runtime = self.server.is_some();
        // Panels and screens that load plugin HTML require a client entry.
        let has_client_ui = self.client.is_some();
        let mut writable_file_panels: Vec<_> = self
            .contributes
            .writable_panels()
            .map(|panel| panel.id.clone())
            .collect();
        writable_file_panels.sort();
        let mut model_tools = self
            .model_tools()
            .iter()
            .map(|tool| tool.id.clone())
            .collect::<Vec<_>>();
        model_tools.sort();
        let mut acp_providers: Vec<_> = self.acp_providers().iter().map(providers::AcpProvider::capability).collect();
        acp_providers.sort_by(|a, b| a.id.cmp(&b.id));
        let (services_provided, services_required) = self
            .services
            .as_ref()
            .map(services::Services::capability_summary)
            .unwrap_or_default();
        PluginCapabilitySummary {
            risk_level: if !acp_providers.is_empty() {
                PluginRiskLevel::Native
            } else if has_server_runtime
                || has_client_ui
                || !lifecycle_hooks.is_empty()
                || !writable_file_panels.is_empty()
                || !model_tools.is_empty()
            {
                PluginRiskLevel::Elevated
            } else {
                PluginRiskLevel::Standard
            },
            has_server_runtime,
            has_client_ui,
            server_methods,
            lifecycle_hooks,
            writable_file_panels,
            model_tools,
            acp_providers,
            services_provided,
            services_required,
        }
    }

    pub fn capability_changed(&self, next: &Self) -> bool {
        let mut current_summary = self.capability_summary();
        let mut next_summary = next.capability_summary();
        // Compare provider recipes below so a translated label change does not revoke consent.
        current_summary.acp_providers.clear();
        next_summary.acp_providers.clear();
        current_summary != next_summary
            || self.server != next.server
            || self.client != next.client
            || self.settings != next.settings
            || self.services != next.services
            || self.events != next.events
            || self.contributes.lifecycle_hooks != next.contributes.lifecycle_hooks
            || self.contributes.client_surfaces != next.contributes.client_surfaces
            || self.contributes.settings_panel != next.contributes.settings_panel
            || self.contributes.plugin_detail != next.contributes.plugin_detail
            || self.contributes.activation_panel != next.contributes.activation_panel
            || self.contributes.screens != next.contributes.screens
            || self.contributes.sidebar_items != next.contributes.sidebar_items
            || self.contributes.sidebar_views != next.contributes.sidebar_views
            // A writable panel can change its file scope without changing its ID.
            || self.contributes.writable_panels().map(|panel| (&panel.id, &panel.extensions))
                .ne(next.contributes.writable_panels().map(|panel| (&panel.id, &panel.extensions)))
            || self.contributes.workspace_badges != next.contributes.workspace_badges
            || self.contributes.usage_sources != next.contributes.usage_sources
            || self.contributes.new_workspace_items != next.contributes.new_workspace_items
            || self.contributes.commands != next.contributes.commands
            || self.contributes.slash_commands != next.contributes.slash_commands
            || self.contributes.header_actions != next.contributes.header_actions
            || self.contributes.attachment_sources != next.contributes.attachment_sources
            || self.contributes.composer_pills != next.contributes.composer_pills
            || self.contributes.session_actions != next.contributes.session_actions
            || self.contributes.input_activities != next.contributes.input_activities
            || self.contributes.timeline_renderers != next.contributes.timeline_renderers
            || self.contributes.timeline_transformers != next.contributes.timeline_transformers
            || self.contributes.model_tools != next.contributes.model_tools
            || providers::adds_or_changes_recipe(self.acp_providers(), next.acp_providers())
    }

    pub(super) fn acp_providers(&self) -> &[providers::AcpProvider] {
        &self.contributes.acp_providers
    }

    pub(super) fn compile_timeline_renderers(&self) -> Result<timeline::Renderers, String> {
        timeline::compile(&self.contributes.timeline_renderers, self.client.is_some())
    }

    pub(super) fn timeline_transformers(&self) -> &[timeline_transform::Transformer] {
        &self.contributes.timeline_transformers
    }

    pub(super) fn model_tools(&self) -> &[ModelTool] {
        &self.contributes.model_tools
    }

    pub(super) fn lifecycle_hooks(&self) -> &[lifecycle::Registration] {
        &self.contributes.lifecycle_hooks
    }

    pub(super) fn usage_source_method(&self, source_id: &str) -> Option<&str> {
        self.contributes
            .usage_sources
            .iter()
            .find(|source| source.id == source_id)
            .map(|source| source.method.as_str())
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

fn valid_panel_text(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 4096
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;
    use crate::host_plugins::{HostPlugins, Mutation};

    fn parse(manifest: &Value) -> Result<Manifest, AppCommandError> {
        Manifest::parse(&manifest.to_string())
    }

    fn client_manifest(contributes: Value) -> Value {
        json!({
            "apiVersion": 2, "id": "test.panels", "name": "Panels", "version": "1.0.0",
            "client": {"entry": "panel.html"}, "contributes": contributes
        })
    }

    #[test]
    fn wave_2c_contributions_trigger_update_review_without_changing_the_summary() {
        let mut manifest = client_manifest(json!({}));
        manifest["server"] = json!({"entry": "sample.mjs", "methods": ["run"]});
        let baseline = parse(&manifest).unwrap();
        let call =
            json!({"id": "run", "title": "Run", "action": {"type": "callMethod", "method": "run"}});
        for (key, entry) in [
            ("commands", call.clone()),
            ("headerActions", call.clone()),
            ("composerPills", call.clone()),
            ("sessionActions", call),
            (
                "slashCommands",
                json!({"name": "run", "description": "Run", "scope": "session", "method": "run"}),
            ),
            (
                "attachmentSources",
                json!({"id": "run", "title": "Run", "method": "run"}),
            ),
            (
                "inputActivities",
                json!({"id": "run", "title": "Run", "method": "run"}),
            ),
        ] {
            let mut next = manifest.clone();
            next["contributes"][key] = json!([entry]);
            let next = parse(&next).unwrap();
            assert_eq!(
                baseline.capability_summary(),
                next.capability_summary(),
                "{key}"
            );
            assert!(baseline.capability_changed(&next), "{key}");
        }
    }

    #[test]
    fn validates_sidebar_views_and_requires_a_client_entry() {
        let manifest = client_manifest(json!({
            "sidebarViews": [{"id": "notes", "title": "Notes", "titleTranslations": {"es": "Notas"}}]
        }));
        let wire = serde_json::to_value(parse(&manifest).unwrap()).unwrap();
        assert_eq!(
            wire["contributes"]["sidebarViews"],
            manifest["contributes"]["sidebarViews"]
        );
        for (field, value) in [
            ("id", json!("with/slash")),
            ("title", json!("")),
            ("titleTranslations", json!({"es": ""})),
        ] {
            let mut invalid = manifest.clone();
            invalid["contributes"]["sidebarViews"][0][field] = value;
            assert!(parse(&invalid).is_err(), "{field}");
        }
        let mut duplicate = manifest.clone();
        let views = duplicate["contributes"]["sidebarViews"]
            .as_array_mut()
            .unwrap();
        views.push(views[0].clone());
        assert!(parse(&duplicate).is_err());
        let mut missing_client = manifest;
        missing_client.as_object_mut().unwrap().remove("client");
        missing_client["server"] = json!({"entry": "server.mjs", "methods": ["read"]});
        assert!(parse(&missing_client)
            .unwrap_err()
            .message
            .contains("Sidebar views need a client entry"));
    }

    #[test]
    fn validates_file_panels_and_requires_a_client_entry() {
        let manifest = client_manifest(json!({
            "filePanels": [{"id": "outline", "title": "Outline", "extensions": ["json", "c++", "htm-4"]}]
        }));
        let wire = serde_json::to_value(parse(&manifest).unwrap()).unwrap();
        assert_eq!(
            wire["contributes"]["filePanels"],
            manifest["contributes"]["filePanels"]
        );
        for (field, value) in [
            ("id", json!("with/slash")),
            ("title", json!("")),
            ("titleTranslations", json!({"es": ""})),
            ("extensions", json!([])),
            ("extensions", json!(["json", "json"])),
            ("extensions", json!([".json"])),
            ("extensions", json!(["JSON"])),
            ("extensions", json!(["-json"])),
            ("extensions", json!(["é"])),
            ("extensions", json!(["a".repeat(17)])),
            (
                "extensions",
                json!((0..17).map(|i| format!("ext{i}")).collect::<Vec<_>>()),
            ),
        ] {
            let mut invalid = manifest.clone();
            invalid["contributes"]["filePanels"][0][field] = value;
            assert!(parse(&invalid).is_err(), "{field}");
        }
        let mut duplicate = manifest.clone();
        let panels = duplicate["contributes"]["filePanels"]
            .as_array_mut()
            .unwrap();
        panels.push(panels[0].clone());
        assert!(parse(&duplicate).is_err());
        let mut missing_client = manifest;
        missing_client.as_object_mut().unwrap().remove("client");
        missing_client["server"] = json!({"entry": "server.mjs", "methods": ["read"]});
        assert!(parse(&missing_client)
            .unwrap_err()
            .message
            .contains("File panels need a client entry"));
    }

    #[test]
    fn file_panel_writes_are_opt_in_and_reported_as_capabilities() {
        let mut manifest = client_manifest(json!({
            "filePanels": [
                {"id": "outline", "title": "Outline", "extensions": ["json"]},
                {"id": "edit", "title": "Editor", "extensions": ["json"]}
            ]
        }));
        let readonly = parse(&manifest).unwrap();
        assert!(readonly
            .capability_summary()
            .writable_file_panels
            .is_empty());
        manifest["contributes"]["filePanels"][1]["writable"] = json!(false);
        let explicit_readonly = parse(&manifest).unwrap();
        assert_eq!(readonly, explicit_readonly);
        let wire = serde_json::to_value(explicit_readonly).unwrap();
        assert!(wire["contributes"]["filePanels"][1]
            .get("writable")
            .is_none());
        for invalid in [json!("true"), json!(1), json!(null)] {
            manifest["contributes"]["filePanels"][1]["writable"] = invalid;
            assert!(parse(&manifest).is_err());
        }
        manifest["contributes"]["filePanels"][1]["writable"] = json!(true);
        let editor = parse(&manifest).unwrap();
        let wire = serde_json::to_value(&editor).unwrap();
        assert_eq!(
            wire["contributes"]["filePanels"],
            manifest["contributes"]["filePanels"]
        );
        let summary = editor.capability_summary();
        assert_eq!(summary.risk_level, PluginRiskLevel::Elevated);
        assert_eq!(summary.writable_file_panels, ["edit"]);
        assert!(readonly.capability_changed(&editor));
        assert_eq!(parse(&wire).unwrap(), editor);

        let mut more_extensions = manifest.clone();
        more_extensions["contributes"]["filePanels"][1]["extensions"] = json!(["json", "jsonc"]);
        let more_extensions = parse(&more_extensions).unwrap();
        assert_eq!(
            editor.capability_summary(),
            more_extensions.capability_summary()
        );
        assert!(editor.capability_changed(&more_extensions));

        manifest["contributes"]["filePanels"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "id": "browser", "title": "Browser", "extensions": ["html"], "writable": true
            }));
        let added = parse(&manifest).unwrap();
        assert_eq!(
            added.capability_summary().writable_file_panels,
            ["browser", "edit"]
        );
        assert!(editor.capability_changed(&added));
    }

    #[test]
    fn workspace_badges_validate_local_methods_and_keep_the_wave_wire_key() {
        let input = json!({
            "apiVersion": 2, "id": "test.badges", "name": "Badges", "version": "1.0.0",
            "server": {"entry": "badge.mjs", "methods": ["badges"]},
            "contributes": {"workspaceBadges": [{
                "id": "status", "title": "Status", "titleTranslations": {"es": "Estado"},
                "method": "badges"
            }]}
        });
        let parsed = parse(&input).unwrap();
        assert_eq!(
            serde_json::to_value(&parsed).unwrap()["contributes"]["workspaceBadges"],
            input["contributes"]["workspaceBadges"],
        );
        let mut original = input.clone();
        let contributes = original["contributes"].as_object_mut().unwrap();
        let badges = contributes.remove("workspaceBadges").unwrap();
        contributes.insert("workspaceRowBadges".into(), badges);
        assert_eq!(parse(&original).unwrap(), parsed);

        let mut duplicate = input.clone();
        let badges = duplicate["contributes"]["workspaceBadges"]
            .as_array_mut()
            .unwrap();
        badges.push(badges[0].clone());
        assert!(parse(&duplicate).is_err());
        let mut unknown = input;
        unknown["contributes"]["workspaceBadges"][0]["method"] = json!("missing");
        assert!(parse(&unknown).is_err());
    }

    #[test]
    fn contribution_changes_trigger_review_with_the_same_server_methods() {
        let baseline = json!({
            "apiVersion": 2, "id": "test.contributions", "name": "Contributions", "version": "1.0.0",
            "server": {"entry": "plugin.mjs", "methods": ["read"]},
            "contributes": {}
        });
        let current = parse(&baseline).unwrap();
        for (name, value) in [
            (
                "workspaceBadges",
                json!({"id": "badge", "title": "Badge", "method": "read"}),
            ),
            (
                "usageSources",
                json!({"id": "usage", "title": "Usage", "method": "read"}),
            ),
            (
                "newWorkspaceItems",
                json!({"id": "item", "title": "Item", "control": {"type": "action", "method": "read"}}),
            ),
        ] {
            let mut next = baseline.clone();
            next["contributes"][name] = json!([value]);
            let next = parse(&next).unwrap();
            assert_eq!(
                current.capability_summary(),
                next.capability_summary(),
                "{name}"
            );
            assert!(current.capability_changed(&next), "{name}");
        }
    }

    fn localized_notes() -> Value {
        json!({
            "apiVersion": 1, "id": "test.notes", "name": "Notes", "version": "1.0.0",
            "nameTranslations": {"es": "Notas", "zh-Hans-CN": "笔记"},
            "contributes": {
                "workspacePanels": [{
                    "id": "notes", "title": "Notes", "titleTranslations": {"es": "Notas"},
                    "view": "text", "text": "Read the README.",
                    "textTranslations": {"es": "Lee el README."}
                }],
                "commands": [{
                    "id": "show-notes", "title": "Show Notes", "titleTranslations": {"es": "Mostrar notas"},
                    "action": {"type": "openWorkspacePanel", "panelId": "notes"}
                }]
            }
        })
    }

    #[test]
    fn preserves_localized_manifest_text_after_reopening_the_catalog() {
        let dir = tempfile::tempdir().unwrap();
        let host = HostPlugins::new(dir.path());
        let localized = localized_notes();
        let mut legacy = localized.clone();
        legacy["id"] = json!("test.legacy-notes");
        legacy.as_object_mut().unwrap().remove("nameTranslations");
        legacy["contributes"]["workspacePanels"][0]
            .as_object_mut()
            .unwrap()
            .remove("titleTranslations");
        legacy["contributes"]["workspacePanels"][0]
            .as_object_mut()
            .unwrap()
            .remove("textTranslations");
        legacy["contributes"]["commands"][0]
            .as_object_mut()
            .unwrap()
            .remove("titleTranslations");
        for manifest in [&localized, &legacy] {
            host.apply(Mutation::Install {
                manifest: manifest.to_string(),
            })
            .unwrap();
        }

        let installed = HostPlugins::new(dir.path()).list().unwrap();
        assert_eq!(installed.len(), 2);
        let rendered = serde_json::to_value(installed).unwrap();
        for expected in [&localized, &legacy] {
            let manifest = rendered
                .as_array()
                .unwrap()
                .iter()
                .map(|plugin| &plugin["manifest"])
                .find(|manifest| manifest["id"] == expected["id"])
                .unwrap();
            assert!(manifest["name"].is_string());
            assert_eq!(
                manifest.get("nameTranslations"),
                expected.get("nameTranslations")
            );
            for contribution in ["workspacePanels", "commands"] {
                assert_eq!(
                    manifest["contributes"][contribution],
                    expected["contributes"][contribution]
                );
            }
        }
    }

    #[test]
    fn rejects_invalid_localized_text_in_a_manifest() {
        for invalid in [
            json!({"zh-cn": "Wrong case"}),
            json!({"zh-Hans-CN": ""}),
            json!({"en": "Invalid\nlabel"}),
            json!({"en": "x".repeat(101)}),
            json!({"en": 1}),
        ] {
            let mut manifest = localized_notes();
            manifest["contributes"]["workspacePanels"][0]["titleTranslations"] = invalid;
            assert!(parse(&manifest).is_err());
        }
        let mut manifest = localized_notes();
        manifest["contributes"]["workspacePanels"][0]["textTranslations"] =
            json!({"en": "x".repeat(4097)});
        assert!(parse(&manifest).is_err());

        let mut manifest = localized_notes();
        manifest["contributes"]["hooks"] =
            json!([{"event": "session.turnCompleted", "action": "recordTurnActivity"}]);
        let panel = &mut manifest["contributes"]["workspacePanels"][0];
        panel["view"] = json!("turnActivity");
        panel.as_object_mut().unwrap().remove("text");
        assert!(parse(&manifest).is_err());
    }

    #[test]
    fn validates_detail_and_activation_contributions_in_the_reviewed_manifest() {
        for field in ["pluginDetail", "activationPanel"] {
            let mut manifest = json!({
                "apiVersion": 2, "id": "test.panels", "name": "Plugin Panels", "version": "1.0.0",
                "server": {"entry": "server.mjs", "methods": ["summary"]},
                "client": {"entry": "panel.html"}, "contributes": {}
            });
            manifest["contributes"][field] = json!({
                "id": "panel", "title": "Panel", "titleTranslations": {"es": "Panel"}
            });
            let parsed = parse(&manifest).unwrap();
            let serialized = serde_json::to_value(&parsed).unwrap();
            assert_eq!(
                serialized["contributes"][field],
                manifest["contributes"][field]
            );
            if field == "pluginDetail" {
                let mut aliased = manifest.clone();
                let contributes = aliased["contributes"].as_object_mut().unwrap();
                let detail = contributes.remove("pluginDetail").unwrap();
                contributes.insert("detailPanel".into(), detail);
                assert_eq!(parse(&aliased).unwrap(), parsed);
            }
            for (key, value) in [("id", "bad/id"), ("title", "")] {
                let mut invalid = manifest.clone();
                invalid["contributes"][field][key] = json!(value);
                assert!(parse(&invalid).is_err());
            }
            manifest.as_object_mut().unwrap().remove("client");
            assert!(parse(&manifest).is_err());
        }
    }

    #[test]
    fn validates_navigation_and_limits_targets_to_the_same_manifest() {
        let manifest = json!({
            "apiVersion": 2, "id": "test.navigation", "name": "Navigation", "version": "1.0.0",
            "client": {"entry": "navigation.html"}, "contributes": {
                "screens": [
                    {"id": "overview", "title": "Overview", "titleTranslations": {"es": "Resumen"}},
                    {"id": "help", "title": "Help"}
                ],
                "sidebarItems": [
                    {"id": "overview", "title": "Overview", "placement": "header", "screenId": "overview"},
                    {"id": "help", "title": "Help", "placement": "footer", "screenId": "help"}
                ],
                "commands": [{"id": "help", "title": "Help", "action": {"type": "openScreen", "screenId": "help"}}]
            }
        });
        let parsed = parse(&manifest).unwrap();
        let wire = serde_json::to_value(&parsed).unwrap();
        for key in ["screens", "sidebarItems", "commands"] {
            assert_eq!(wire["contributes"][key], manifest["contributes"][key]);
        }
        for key in ["screens", "sidebarItems"] {
            let mut duplicate = manifest.clone();
            duplicate["contributes"][key][1]["id"] = json!("overview");
            assert!(parse(&duplicate).is_err());

            let mut too_many = manifest.clone();
            let entries = too_many["contributes"][key].as_array_mut().unwrap();
            let template = entries[0].clone();
            for index in entries.len()..=MAX_CONTRIBUTIONS {
                let mut entry = template.clone();
                entry["id"] = json!(format!("item-{index}"));
                entries.push(entry);
            }
            assert!(parse(&too_many).is_err());
        }
        let mut missing_client = manifest.clone();
        missing_client.as_object_mut().unwrap().remove("client");
        missing_client["server"] = json!({"entry": "server.mjs", "methods": ["describe"]});
        assert!(parse(&missing_client)
            .unwrap_err()
            .to_string()
            .contains("need a client entry"));

        for (key, value) in [("screenId", "other.overview"), ("placement", "middle")] {
            let mut invalid = manifest.clone();
            invalid["contributes"]["sidebarItems"][0][key] = json!(value);
            assert!(parse(&invalid).is_err());
        }
        let mut invalid = manifest.clone();
        invalid["contributes"]["commands"][0]["action"]["screenId"] = json!("other.help");
        assert!(parse(&invalid).is_err());
        invalid["contributes"]["commands"][0]["action"] =
            json!({"kind": "openScreen", "screenId": "help"});
        assert!(parse(&invalid).is_err());

        let mut retargeted = manifest.clone();
        retargeted["contributes"]["commands"][0]["action"]["screenId"] = json!("overview");
        let retargeted = parse(&retargeted).unwrap();
        assert_eq!(parsed.capability_summary(), retargeted.capability_summary());
        assert!(parsed.capability_changed(&retargeted));
        assert_eq!(
            parsed.capability_summary().risk_level,
            PluginRiskLevel::Elevated
        );
        assert!(parsed.capability_summary().has_client_ui);
    }
}
