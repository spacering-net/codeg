use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::common::{
    deserialize_id, deserialize_non_empty, deserialize_optional_non_empty, invalid, valid_id,
    valid_label, MAX_CONTRIBUTIONS, MAX_MANIFEST_BYTES,
};
use crate::app_error::AppCommandError;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Manifest {
    api_version: u32,
    #[serde(deserialize_with = "deserialize_id")]
    pub(super) id: String,
    #[serde(deserialize_with = "deserialize_non_empty")]
    name: String,
    pub(super) version: String,
    contributes: Contributions,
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
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
enum PanelView {
    TurnActivity,
    Text,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PluginCommand {
    #[serde(deserialize_with = "deserialize_id")]
    id: String,
    #[serde(deserialize_with = "deserialize_non_empty")]
    title: String,
    action: CommandAction,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum CommandAction {
    OpenWorkspacePanel {
        #[serde(deserialize_with = "deserialize_id")]
        panel_id: String,
    },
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
        if self.api_version != 1 {
            return Err(format!(
                "Unsupported plugin API version: {}",
                self.api_version
            ));
        }
        if !valid_id(&self.id) || !valid_label(&self.name) {
            return Err("Invalid plugin ID or name".to_owned());
        }
        if self.version.len() > 128 || semver::Version::parse(&self.version).is_err() {
            return Err("Invalid plugin version. Use semantic versioning.".to_owned());
        }
        let Contributions {
            workspace_panels,
            commands,
            hooks,
        } = &self.contributes;
        if workspace_panels.is_empty()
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
            match (&panel.view, &panel.text) {
                (PanelView::TurnActivity, None) if !hooks.is_empty() => {}
                (PanelView::Text, Some(text)) if !text.trim().is_empty() && text.len() <= 4096 => {}
                _ => return Err("A text panel needs text up to 4 KiB and a turn activity panel needs a turn hook".to_owned()),
            }
        }
        let mut command_ids = BTreeSet::new();
        for command in commands {
            let CommandAction::OpenWorkspacePanel { panel_id } = &command.action;
            if !valid_id(&command.id)
                || !valid_label(&command.title)
                || !command_ids.insert(&command.id)
                || !panels.contains(panel_id)
            {
                return Err("Invalid or duplicate command, or unknown target panel".to_owned());
            }
        }
        Ok(())
    }

    pub fn capability_summary(&self) -> PluginCapabilitySummary {
        // API v1 panels and commands use built-in host views and actions.
        let lifecycle_hooks = self
            .contributes
            .hooks
            .iter()
            .map(|hook| match hook.event {
                HookEvent::TurnCompleted => LifecycleHookSummary {
                    event: "session.turnCompleted".into(),
                    blocking: false,
                },
            })
            .collect();
        PluginCapabilitySummary {
            lifecycle_hooks,
            ..Default::default()
        }
    }

    pub fn capability_changed(&self, next: &Self) -> bool {
        self.capability_summary() != next.capability_summary()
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
