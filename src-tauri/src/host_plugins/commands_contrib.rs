use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use super::common::{
    deserialize_id, deserialize_non_empty, present, valid_id, valid_label, PluginUiAction,
    UiActionTargets, MAX_CONTRIBUTIONS,
};
use super::manifest::ServerModule;
use super::text::{valid_locale, valid_optional_label, LocalizedText, Translations};

const MAX_COMMAND_KEYWORDS: usize = 8;
const MAX_COMMAND_KEYWORD_CHARS: usize = 32;

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PluginCommand {
    #[serde(deserialize_with = "deserialize_id")]
    id: String,
    #[serde(deserialize_with = "deserialize_non_empty")]
    title: String,
    #[serde(default, skip_serializing_if = "Translations::is_empty")]
    title_translations: Translations,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    description: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    description_translations: Option<Translations>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    keywords: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    keywords_translations: BTreeMap<String, Vec<String>>,
    #[serde(default, skip_serializing_if = "CommandScope::is_workspace")]
    scope: CommandScope,
    action: PluginUiAction,
}

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
enum CommandScope {
    Global,
    #[default]
    Workspace,
    Session,
}

impl CommandScope {
    fn is_workspace(&self) -> bool {
        *self == Self::Workspace
    }
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct HeaderAction {
    #[serde(deserialize_with = "deserialize_id")]
    id: String,
    title: String,
    #[serde(default, skip_serializing_if = "Translations::is_empty")]
    title_translations: Translations,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    label: Option<String>,
    #[serde(default, skip_serializing_if = "Translations::is_empty")]
    label_translations: Translations,
    action: PluginUiAction,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct SlashCommand {
    name: String,
    description: String,
    #[serde(default, skip_serializing_if = "Translations::is_empty")]
    description_translations: Translations,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    argument_hint: Option<String>,
    scope: SlashCommandScope,
    method: String,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase")]
enum SlashCommandScope {
    Workspace,
    Session,
}

fn valid_keywords(keywords: &[String]) -> bool {
    let mut unique = BTreeSet::new();
    keywords.len() <= MAX_COMMAND_KEYWORDS
        && keywords.iter().all(|keyword| {
            valid_label(keyword)
                && keyword.chars().count() <= MAX_COMMAND_KEYWORD_CHARS
                && unique.insert(keyword)
        })
}

fn validate_host_action(
    action: &PluginUiAction,
    targets: &UiActionTargets<'_>,
) -> Result<(), &'static str> {
    match action {
        PluginUiAction::OpenWorkspacePanel { .. }
        | PluginUiAction::OpenScreen { .. }
        | PluginUiAction::CallMethod { .. } => action.validate(targets),
        PluginUiAction::OpenClientSurface { .. } | PluginUiAction::InsertText { .. } => {
            Err("only openWorkspacePanel, openScreen and callMethod are supported")
        }
    }
}

pub(super) fn validate_commands(
    commands: &[PluginCommand],
    targets: &UiActionTargets<'_>,
) -> Result<(), String> {
    let mut ids = BTreeSet::new();
    for command in commands {
        if !valid_id(&command.id)
            || !LocalizedText::new(&command.title, &command.title_translations).valid_label()
            || !ids.insert(&command.id)
        {
            return Err("Invalid or duplicate plugin command".into());
        }
        if !valid_optional_label(
            command.description.as_deref(),
            command.description_translations.as_ref(),
        ) {
            return Err("Invalid plugin command description or translations".into());
        }
        if !valid_keywords(&command.keywords)
            || !command
                .keywords_translations
                .iter()
                .all(|(locale, keywords)| valid_locale(locale) && valid_keywords(keywords))
        {
            return Err("Provide up to 8 unique command keywords of 1 to 32 characters per locale, with valid locale keys".into());
        }
        if command.scope == CommandScope::Global
            && matches!(command.action, PluginUiAction::OpenWorkspacePanel { .. })
        {
            return Err("A global command cannot open a workspace panel".into());
        }
        validate_host_action(&command.action, targets)
            .map_err(|error| format!("Plugin command {:?}: {error}", command.id))?;
    }
    Ok(())
}

pub(super) fn validate_header_actions(
    actions: &[HeaderAction],
    targets: &UiActionTargets<'_>,
) -> Result<(), String> {
    if actions.len() > MAX_CONTRIBUTIONS {
        return Err("Provide up to 16 workspace header actions".into());
    }
    let mut ids = BTreeSet::new();
    for action in actions {
        if !valid_id(&action.id)
            || !LocalizedText::new(&action.title, &action.title_translations).valid_label()
            || !ids.insert(&action.id)
        {
            return Err("Invalid or duplicate workspace header action".into());
        }
        if !valid_optional_label(
            action.label.as_deref(),
            (!action.label_translations.is_empty()).then_some(&action.label_translations),
        ) {
            return Err("Invalid workspace header action label or translations".into());
        }
        validate_host_action(&action.action, targets)
            .map_err(|error| format!("Workspace header action {:?}: {error}", action.id))?;
    }
    Ok(())
}

pub(super) fn validate_slash_commands(
    commands: &[SlashCommand],
    server: Option<&ServerModule>,
) -> Result<(), String> {
    if commands.is_empty() {
        return Ok(());
    }
    let server = server.ok_or("Slash commands need a plugin server module")?;
    let mut names = BTreeSet::new();
    if commands.len() > MAX_CONTRIBUTIONS
        || commands.iter().any(|command| {
            command.name.len() > 48
                || !valid_id(&command.name)
                || command.name.contains('.')
                || !names.insert(&command.name)
                || !LocalizedText::new(&command.description, &command.description_translations)
                    .valid_label()
                || command
                    .argument_hint
                    .as_deref()
                    .is_some_and(|hint| !valid_label(hint))
                || !server.has_method(&command.method)
        })
    {
        return Err("Provide up to 16 slash commands with unique names, valid labels and declared server methods".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{path::Path, sync::Arc};

    use serde_json::{json, Value};

    use super::MAX_CONTRIBUTIONS;
    use crate::host_plugins::{source::Registry, HostPlugins, Manifest, Mutation};

    const SAMPLE: &str = include_str!("../../../examples/plugins/turn-activity/codeg-plugin.json");
    const COMPOSER_COMMANDS: &str =
        include_str!("../../tests/fixtures/host_plugins/composer-commands/codeg-plugin.json");
    const HEADER_ACTIONS_EXAMPLE: &str =
        include_str!("../../tests/fixtures/host_plugins/header-actions/codeg-plugin.json");
    const COMMAND_PALETTE: &str =
        include_str!("../../tests/fixtures/host_plugins/command-palette/codeg-plugin.json");

    #[test]
    fn validates_slash_commands_against_their_own_server_methods() {
        let source = COMPOSER_COMMANDS;
        let manifest: serde_json::Value = serde_json::from_str(source).unwrap();
        let wire = serde_json::to_value(Manifest::parse(source).unwrap()).unwrap();
        assert_eq!(
            wire["contributes"]["slashCommands"],
            manifest["contributes"]["slashCommands"]
        );
        for (field, value) in [
            ("name", json!("/workspace-check")),
            ("name", json!("x".repeat(49))),
            ("name", json!("session-check")),
            ("name", json!("plugin.command")),
            ("description", json!("\n")),
            ("descriptionTranslations", json!({ "en": "" })),
            ("argumentHint", json!("")),
            ("scope", json!("global")),
            ("method", json!("not-registered")),
        ] {
            let mut invalid = manifest.clone();
            invalid["contributes"]["slashCommands"][0][field] = value;
            assert!(Manifest::parse(&invalid.to_string()).is_err(), "{field}");
        }

        let mut too_many = manifest.clone();
        let commands = too_many["contributes"]["slashCommands"]
            .as_array_mut()
            .unwrap();
        let template = commands[0].clone();
        for index in commands.len()..=MAX_CONTRIBUTIONS {
            let mut command = template.clone();
            command["name"] = json!(format!("command-{index}"));
            commands.push(command);
        }
        assert!(Manifest::parse(&too_many.to_string()).is_err());

        let mut missing_entry = manifest;
        missing_entry.as_object_mut().unwrap().remove("server");
        missing_entry["client"] = json!({ "entry": "panel.html" });
        let error = Manifest::parse(&missing_entry.to_string()).unwrap_err();
        assert!(error.to_string().contains("need a plugin server module"));
    }

    #[test]
    fn round_trips_workspace_header_actions_and_preserves_existing_manifests() {
        let example: Value = serde_json::from_str(HEADER_ACTIONS_EXAMPLE).unwrap();
        let parsed = Manifest::parse(HEADER_ACTIONS_EXAMPLE).unwrap();
        let serialized = serde_json::to_value(&parsed).unwrap();
        assert_eq!(
            serialized["contributes"]["headerActions"],
            example["contributes"]["headerActions"]
        );
        assert_eq!(Manifest::parse(&serialized.to_string()).unwrap(), parsed);

        let legacy = Manifest::parse(SAMPLE).unwrap();
        let mut serialized = serde_json::to_value(&legacy).unwrap();
        assert!(serialized["contributes"].get("headerActions").is_none());
        serialized["contributes"]["headerActions"] = json!([]);
        assert_eq!(Manifest::parse(&serialized.to_string()).unwrap(), legacy);

        serialized["contributes"]["headerActions"] = json!([{
            "id": "activity",
            "title": "Show turn activity",
            "action": { "type": "openWorkspacePanel", "panelId": "activity" }
        }]);
        let parsed = Manifest::parse(&serialized.to_string()).unwrap();
        assert_eq!(
            serde_json::to_value(parsed).unwrap()["contributes"]["headerActions"],
            serialized["contributes"]["headerActions"]
        );
    }

    #[test]
    fn validates_workspace_header_action_limits_ids_and_labels() {
        let example: Value = serde_json::from_str(HEADER_ACTIONS_EXAMPLE).unwrap();
        let mut manifest = example.clone();
        let actions = manifest["contributes"]["headerActions"]
            .as_array_mut()
            .unwrap();
        let template = actions[0].clone();
        for index in actions.len()..MAX_CONTRIBUTIONS {
            let mut action = template.clone();
            action["id"] = json!(format!("action-{index}"));
            actions.push(action);
        }
        Manifest::parse(&manifest.to_string()).unwrap();
        let mut additional = template;
        additional["id"] = json!("extra-action");
        manifest["contributes"]["headerActions"]
            .as_array_mut()
            .unwrap()
            .push(additional);
        assert!(Manifest::parse(&manifest.to_string()).is_err());

        for (field, invalid) in [
            ("id", json!("show-overview")),
            ("id", json!("bad/id")),
            ("title", json!("")),
            ("titleTranslations", json!({ "es": "" })),
            ("label", json!(" \t")),
            ("label", json!(null)),
            ("labelTranslations", json!({ "zh-cn": "Wrong locale" })),
            ("labelTranslations", json!({ "es": "x".repeat(101) })),
        ] {
            let mut invalid_manifest = example.clone();
            invalid_manifest["contributes"]["headerActions"][0][field] = invalid;
            assert!(Manifest::parse(&invalid_manifest.to_string()).is_err());
        }

        let mut missing_label = example;
        missing_label["contributes"]["headerActions"][0]
            .as_object_mut()
            .unwrap()
            .remove("label");
        assert!(Manifest::parse(&missing_label.to_string()).is_err());
    }

    #[test]
    fn rejects_header_actions_with_missing_or_foreign_targets() {
        let example: Value = serde_json::from_str(HEADER_ACTIONS_EXAMPLE).unwrap();
        for (index, field) in [(0, "panelId"), (1, "screenId"), (2, "method")] {
            for target in ["", "another-plugin.target"] {
                let mut manifest = example.clone();
                manifest["contributes"]["headerActions"][index]["action"][field] = json!(target);
                assert!(Manifest::parse(&manifest.to_string()).is_err());
            }
        }

        let mut missing_client = example.clone();
        missing_client.as_object_mut().unwrap().remove("client");
        let contributes = missing_client["contributes"].as_object_mut().unwrap();
        contributes.remove("workspacePanels");
        contributes.insert(
            "headerActions".into(),
            json!([example["contributes"]["headerActions"][1]]),
        );
        assert!(Manifest::parse(&missing_client.to_string()).is_err());

        let mut missing_server = example;
        missing_server.as_object_mut().unwrap().remove("server");
        assert!(Manifest::parse(&missing_server.to_string()).is_err());
    }

    #[test]
    fn rejects_unknown_header_action_fields_and_types() {
        let example: Value = serde_json::from_str(HEADER_ACTIONS_EXAMPLE).unwrap();
        let mut unknown_field = example.clone();
        unknown_field["contributes"]["headerActions"][0]["tooltip"] = json!("Unknown");
        assert!(Manifest::parse(&unknown_field.to_string()).is_err());
        for index in 0..3 {
            let mut unknown_target_field = example.clone();
            unknown_target_field["contributes"]["headerActions"][index]["action"]["extra"] =
                json!(true);
            assert!(Manifest::parse(&unknown_target_field.to_string()).is_err());
        }
        let mut unknown_type = example;
        unknown_type["contributes"]["headerActions"][0]["action"] = json!({ "type": "runScript" });
        assert!(Manifest::parse(&unknown_type.to_string()).is_err());
    }

    #[tokio::test]
    async fn installs_header_actions_example_and_calls_its_enabled_module() {
        let data = tempfile::tempdir().unwrap();
        let host = Arc::new(HostPlugins::new(data.path()));
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/host_plugins/header-actions");
        let preview = host
            .preview_install(source.to_str().unwrap(), Registry::Npm, None)
            .await
            .unwrap();
        let reviewed = serde_json::to_value(&preview).unwrap();
        let id = reviewed["manifest"]["id"].as_str().unwrap().to_owned();
        host.confirm_install(preview.ticket).unwrap();
        let input = json!({ "folderId": 42 });
        assert!(host
            .call(&id, "describe".into(), input.clone(), None)
            .await
            .is_err());

        host.apply_async(Mutation::SetEnabled {
            id: id.clone(),
            enabled: true,
            review_acknowledged: false,
            review_fingerprint: None,
        })
        .await
        .unwrap();
        assert_eq!(
            host.client_html(&id).unwrap().as_ref(),
            include_str!("../../tests/fixtures/host_plugins/header-actions/actions.html")
        );
        assert_eq!(
            host.call(&id, "describe".into(), input.clone(), None)
                .await
                .unwrap(),
            json!("Workspace #42 is active.")
        );

        host.apply_async(Mutation::SetEnabled {
            id: id.clone(),
            enabled: false,
            review_acknowledged: false,
            review_fingerprint: None,
        })
        .await
        .unwrap();
        assert!(host.client_html(&id).is_err());
        assert!(host
            .call(&id, "describe".into(), input, None)
            .await
            .is_err());
    }

    #[test]
    fn existing_workspace_commands_round_trip_without_new_fields() {
        for source in [
            SAMPLE,
            include_str!("../../../examples/plugins/workspace-inspector/codeg-plugin.json"),
        ] {
            let original: Value = serde_json::from_str(source).unwrap();
            let parsed = Manifest::parse(source).unwrap();
            let serialized = serde_json::to_value(&parsed).unwrap();
            assert_eq!(
                serialized["contributes"]["commands"],
                original["contributes"]["commands"]
            );
            if source == SAMPLE {
                assert_eq!(serialized, original);
            }

            let mut explicit = original;
            explicit["contributes"]["commands"][0]["scope"] = json!("workspace");
            explicit["contributes"]["commands"][0]["keywords"] = json!([]);
            assert_eq!(Manifest::parse(&explicit.to_string()).unwrap(), parsed);
        }
    }

    #[test]
    fn validates_and_round_trips_all_command_scopes_and_actions() {
        let example: Value = serde_json::from_str(COMMAND_PALETTE).unwrap();
        let parsed = Manifest::parse(COMMAND_PALETTE).unwrap();
        let serialized = serde_json::to_value(&parsed).unwrap();
        let mut expected = example.clone();
        for command in expected["contributes"]["commands"].as_array_mut().unwrap() {
            if command["scope"] == "workspace" {
                command.as_object_mut().unwrap().remove("scope");
            }
        }
        assert_eq!(
            serialized["contributes"]["commands"],
            expected["contributes"]["commands"]
        );
        assert_eq!(Manifest::parse(&serialized.to_string()).unwrap(), parsed);

        let actions = [
            json!({ "type": "openWorkspacePanel", "panelId": "notes" }),
            json!({ "type": "openScreen", "screenId": "guide" }),
            json!({ "type": "callMethod", "method": "describe-context" }),
        ];
        for scope in ["global", "workspace", "session"] {
            for action in &actions {
                let mut manifest = example.clone();
                let mut command = json!({
                    "id": "test-command", "title": "Test command", "scope": scope, "action": action
                });
                manifest["contributes"]["commands"] = json!([command]);
                let parsed = Manifest::parse(&manifest.to_string());
                if scope == "global" && action["type"] == "openWorkspacePanel" {
                    assert!(parsed.unwrap_err().message.contains("global command"));
                    continue;
                }
                let parsed = parsed.unwrap();
                if scope == "workspace" {
                    command.as_object_mut().unwrap().remove("scope");
                }
                let serialized = serde_json::to_value(&parsed).unwrap();
                assert_eq!(serialized["contributes"]["commands"], json!([command]));
                assert_eq!(Manifest::parse(&serialized.to_string()).unwrap(), parsed);
            }
        }
    }

    #[test]
    fn rejects_commands_with_missing_or_foreign_targets() {
        let example: Value = serde_json::from_str(COMMAND_PALETTE).unwrap();
        for (index, field) in [(0, "screenId"), (1, "panelId"), (2, "method")] {
            for target in ["", "another-plugin.target"] {
                let mut manifest = example.clone();
                manifest["contributes"]["commands"][index]["action"][field] = json!(target);
                assert!(Manifest::parse(&manifest.to_string()).is_err());
            }
        }
        for field in ["client", "server"] {
            let mut manifest = example.clone();
            manifest.as_object_mut().unwrap().remove(field);
            assert!(Manifest::parse(&manifest.to_string()).is_err());
        }
        for field in ["workspacePanels", "screens"] {
            let mut manifest = example.clone();
            manifest["contributes"]
                .as_object_mut()
                .unwrap()
                .remove(field);
            assert!(Manifest::parse(&manifest.to_string()).is_err());
        }
    }

    #[test]
    fn validates_command_limits_keywords_and_descriptions() {
        let example: Value = serde_json::from_str(COMMAND_PALETTE).unwrap();
        let mut manifest = example.clone();
        let commands = manifest["contributes"]["commands"].as_array_mut().unwrap();
        let template = commands[0].clone();
        for index in commands.len()..MAX_CONTRIBUTIONS {
            let mut command = template.clone();
            command["id"] = json!(format!("command-{index}"));
            commands.push(command);
        }
        Manifest::parse(&manifest.to_string()).unwrap();
        let mut additional = template;
        additional["id"] = json!("extra-command");
        manifest["contributes"]["commands"]
            .as_array_mut()
            .unwrap()
            .push(additional);
        assert!(Manifest::parse(&manifest.to_string()).is_err());

        let mut max_keywords = example.clone();
        max_keywords["contributes"]["commands"][0]["keywords"] = json!([
            "一".repeat(32),
            "two",
            "three",
            "four",
            "five",
            "six",
            "seven",
            "eight"
        ]);
        Manifest::parse(&max_keywords.to_string()).unwrap();

        for (field, invalid) in [
            ("id", json!("show-notes")),
            ("id", json!("bad/id")),
            ("title", json!("")),
            ("titleTranslations", json!({ "es": "" })),
            ("description", json!("")),
            (
                "descriptionTranslations",
                json!({ "zh-cn": "Invalid locale" }),
            ),
            ("descriptionTranslations", json!({ "es": "x".repeat(101) })),
            (
                "keywords",
                json!(["a", "b", "c", "d", "e", "f", "g", "h", "i"]),
            ),
            ("keywords", json!(["repeat", "repeat"])),
            ("keywords", json!([" \t"])),
            ("keywords", json!(["一".repeat(33)])),
        ] {
            let mut manifest = example.clone();
            manifest["contributes"]["commands"][0][field] = invalid;
            assert!(Manifest::parse(&manifest.to_string()).is_err(), "{field}");
        }
        let mut missing_description = example;
        missing_description["contributes"]["commands"][0]
            .as_object_mut()
            .unwrap()
            .remove("description");
        assert!(Manifest::parse(&missing_description.to_string()).is_err());
    }

    #[test]
    fn rejects_unknown_command_fields_and_invalid_json_types() {
        let example: Value = serde_json::from_str(COMMAND_PALETTE).unwrap();
        for (field, invalid) in [
            ("scope", json!("app")),
            ("scope", json!(null)),
            ("description", json!(42)),
            ("description", json!(null)),
            ("descriptionTranslations", json!({ "es": 42 })),
            ("keywords", json!([42])),
            ("tooltip", json!("Unknown")),
            (
                "action",
                json!({ "type": "openScreen", "screenId": "guide", "extra": true }),
            ),
            ("action", json!({ "type": "openScreen", "screenId": 42 })),
            ("action", json!({ "type": "runScript" })),
        ] {
            let mut manifest = example.clone();
            manifest["contributes"]["commands"][0][field] = invalid;
            assert!(Manifest::parse(&manifest.to_string()).is_err(), "{field}");
        }
    }

    #[test]
    fn localizes_command_keywords_with_the_same_limits_per_locale() {
        let mut manifest: Value = serde_json::from_str(COMMAND_PALETTE).unwrap();
        let translations = json!({"es": ["ayuda", "guía"], "zh-CN": ["指南"]});
        manifest["contributes"]["commands"][0]["keywordsTranslations"] = translations.clone();
        let parsed = Manifest::parse(&manifest.to_string()).unwrap();
        let wire = serde_json::to_value(parsed).unwrap();
        assert_eq!(
            wire["contributes"]["commands"][0]["keywordsTranslations"],
            translations
        );

        for invalid in [
            json!(null),
            json!({"zh-cn": ["指南"]}),
            json!({"es": "ayuda"}),
            json!({"es": [" "]}),
            json!({"es": ["guía", "guía"]}),
            json!({"es": ["a", "b", "c", "d", "e", "f", "g", "h", "i"]}),
            json!({"zh-CN": ["一".repeat(33)]}),
        ] {
            manifest["contributes"]["commands"][0]["keywordsTranslations"] = invalid;
            assert!(Manifest::parse(&manifest.to_string()).is_err());
        }
    }

    #[test]
    fn commands_and_header_actions_reject_composer_only_actions_and_legacy_tags() {
        for (fixture, key) in [
            (COMMAND_PALETTE, "commands"),
            (HEADER_ACTIONS_EXAMPLE, "headerActions"),
        ] {
            let mut manifest: Value = serde_json::from_str(fixture).unwrap();
            manifest["contributes"]["clientSurfaces"] =
                json!([{"id": "tools", "title": "Tools", "slot": "composer"}]);
            for invalid in [
                json!({"type": "insertText", "text": "Review"}),
                json!({"type": "openClientSurface", "surfaceId": "tools"}),
                json!({"kind": "callMethod", "method": "describe"}),
            ] {
                manifest["contributes"][key][0]["action"] = invalid;
                assert!(Manifest::parse(&manifest.to_string()).is_err(), "{key}");
            }
        }
    }

    #[tokio::test]
    async fn installs_command_palette_and_dispatches_example_methods() {
        let data = tempfile::tempdir().unwrap();
        let host = Arc::new(HostPlugins::new(data.path()));
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/host_plugins/command-palette");
        let preview = host
            .preview_install(source.to_str().unwrap(), Registry::Npm, None)
            .await
            .unwrap();
        let reviewed = serde_json::to_value(&preview).unwrap();
        let id = reviewed["manifest"]["id"].as_str().unwrap().to_owned();
        host.confirm_install(preview.ticket).unwrap();
        host.apply_async(Mutation::SetEnabled {
            id: id.clone(),
            enabled: true,
            review_acknowledged: false,
            review_fingerprint: None,
        })
        .await
        .unwrap();
        assert_eq!(
            host.client_html(&id).unwrap().as_ref(),
            include_str!("../../tests/fixtures/host_plugins/command-palette/guide.html")
        );
        for (input, expected) in [
            (
                json!({ "scope": "workspace", "folderId": 42, "conversationId": null }),
                "Workspace #42",
            ),
            (
                json!({ "scope": "session", "folderId": 42, "conversationId": 7 }),
                "Conversation #7 in workspace #42",
            ),
            (
                json!({ "scope": "session", "folderId": null, "conversationId": 7 }),
                "Conversation #7 without a workspace",
            ),
        ] {
            let conversation_id = input["conversationId"]
                .as_i64()
                .and_then(|id| i32::try_from(id).ok());
            assert_eq!(
                host.call(&id, "describe-context".into(), input, conversation_id)
                    .await
                    .unwrap(),
                json!(expected)
            );
        }
    }
}
