use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::common::{deserialize_id, present, MAX_CONTRIBUTIONS};
use super::manifest::ServerModule;
use super::text::{valid_optional_label, LocalizedText, Translations};

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct AttachmentSource {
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
    picker_title: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    picker_title_translations: Option<Translations>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    search_placeholder: Option<String>,
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    search_placeholder_translations: Option<Translations>,
    method: String,
}

pub(super) fn validate(
    sources: &[AttachmentSource],
    server: Option<&ServerModule>,
) -> Result<(), String> {
    if sources.len() > MAX_CONTRIBUTIONS {
        return Err("Provide up to 16 attachment sources".into());
    }
    let mut ids = BTreeSet::new();
    for source in sources {
        if !ids.insert(&source.id)
            || !LocalizedText::new(&source.title, &source.title_translations).valid_label()
        {
            return Err("Invalid or duplicate attachment source".into());
        }
        if !valid_optional_label(
            source.picker_title.as_deref(),
            source.picker_title_translations.as_ref(),
        ) || !valid_optional_label(
            source.search_placeholder.as_deref(),
            source.search_placeholder_translations.as_ref(),
        ) {
            return Err("Invalid attachment source picker text or translations".into());
        }
        if !server.is_some_and(|server| server.has_method(&source.method)) {
            return Err(
                "An attachment source must use a declared server method from this plugin".into(),
            );
        }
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
    const ISSUE_ATTACHMENTS: &str =
        include_str!("../../tests/fixtures/host_plugins/issue-attachments/codeg-plugin.json");

    #[test]
    fn attachment_sources_round_trip_and_are_omitted_from_existing_manifests() {
        let mut example: Value = serde_json::from_str(ISSUE_ATTACHMENTS).unwrap();
        let parsed = Manifest::parse(ISSUE_ATTACHMENTS).unwrap();
        let serialized = serde_json::to_value(&parsed).unwrap();
        assert_eq!(
            serialized["contributes"]["attachmentSources"],
            example["contributes"]["attachmentSources"]
        );
        assert_eq!(Manifest::parse(&serialized.to_string()).unwrap(), parsed);

        let source = example["contributes"]["attachmentSources"][0]
            .as_object_mut()
            .unwrap();
        for field in [
            "titleTranslations",
            "pickerTitle",
            "pickerTitleTranslations",
            "searchPlaceholder",
            "searchPlaceholderTranslations",
        ] {
            source.remove(field);
        }
        let minimal = Manifest::parse(&example.to_string()).unwrap();
        assert_eq!(
            serde_json::to_value(minimal).unwrap()["contributes"]["attachmentSources"],
            example["contributes"]["attachmentSources"]
        );

        let legacy = Manifest::parse(SAMPLE).unwrap();
        let mut serialized = serde_json::to_value(&legacy).unwrap();
        assert!(serialized["contributes"].get("attachmentSources").is_none());
        serialized["contributes"]["attachmentSources"] = json!([]);
        assert_eq!(Manifest::parse(&serialized.to_string()).unwrap(), legacy);
    }

    #[test]
    fn limits_attachment_sources_and_rejects_duplicate_or_invalid_ids() {
        let example: Value = serde_json::from_str(ISSUE_ATTACHMENTS).unwrap();
        let template = example["contributes"]["attachmentSources"][0].clone();
        let mut manifest = example.clone();
        let sources = (0..MAX_CONTRIBUTIONS).map(|index| {
            let mut source = template.clone();
            source["id"] = json!(format!("issues-{index}"));
            source
        });
        manifest["contributes"]["attachmentSources"] = Value::Array(sources.collect());
        Manifest::parse(&manifest.to_string()).unwrap();
        manifest["contributes"]["attachmentSources"]
            .as_array_mut()
            .unwrap()
            .push(template.clone());
        assert!(Manifest::parse(&manifest.to_string()).is_err());

        let mut duplicate = example.clone();
        duplicate["contributes"]["attachmentSources"] = json!([template, template]);
        assert!(Manifest::parse(&duplicate.to_string()).is_err());

        let mut invalid_id = example;
        invalid_id["contributes"]["attachmentSources"][0]["id"] = json!("invalid/id");
        assert!(Manifest::parse(&invalid_id.to_string()).is_err());
    }

    #[test]
    fn attachment_sources_require_a_method_from_the_same_server_module() {
        let example: Value = serde_json::from_str(ISSUE_ATTACHMENTS).unwrap();
        for method in ["", "another-plugin.search"] {
            let mut undeclared = example.clone();
            undeclared["contributes"]["attachmentSources"][0]["method"] = json!(method);
            assert!(Manifest::parse(&undeclared.to_string()).is_err());
        }

        let mut missing_server = example.clone();
        missing_server.as_object_mut().unwrap().remove("server");
        missing_server["client"] = json!({ "entry": "client.html" });
        let error = Manifest::parse(&missing_server.to_string()).unwrap_err();
        assert!(error.message.contains("declared server method"));

        let mut missing_entry = example;
        missing_entry["server"]
            .as_object_mut()
            .unwrap()
            .remove("entry");
        assert!(Manifest::parse(&missing_entry.to_string()).is_err());
    }

    #[test]
    fn attachment_source_text_and_translations_need_valid_fallbacks() {
        let example: Value = serde_json::from_str(ISSUE_ATTACHMENTS).unwrap();
        for field in ["title", "pickerTitle", "searchPlaceholder"] {
            let mut manifest = example.clone();
            manifest["contributes"]["attachmentSources"][0][field] = json!(" \t");
            assert!(Manifest::parse(&manifest.to_string()).is_err(), "{field}");
        }
        for field in [
            "titleTranslations",
            "pickerTitleTranslations",
            "searchPlaceholderTranslations",
        ] {
            let mut manifest = example.clone();
            manifest["contributes"]["attachmentSources"][0][field] = json!({ "es": "" });
            assert!(Manifest::parse(&manifest.to_string()).is_err(), "{field}");
        }
        for field in ["pickerTitle", "searchPlaceholder"] {
            let mut manifest = example.clone();
            manifest["contributes"]["attachmentSources"][0]
                .as_object_mut()
                .unwrap()
                .remove(field);
            assert!(Manifest::parse(&manifest.to_string()).is_err(), "{field}");
        }
    }

    #[test]
    fn rejects_unknown_attachment_source_fields_and_invalid_types() {
        let example: Value = serde_json::from_str(ISSUE_ATTACHMENTS).unwrap();
        for (field, invalid) in [
            ("endpoint", json!("unknown")),
            ("method", json!(42)),
            ("pickerTitle", json!(null)),
            ("searchPlaceholder", json!(42)),
            ("pickerTitleTranslations", json!(null)),
            ("searchPlaceholderTranslations", json!({ "es": 42 })),
        ] {
            let mut manifest = example.clone();
            manifest["contributes"]["attachmentSources"][0][field] = invalid;
            assert!(Manifest::parse(&manifest.to_string()).is_err(), "{field}");
        }
    }

    #[tokio::test]
    async fn searches_installed_issue_attachment_source() {
        let data = tempfile::tempdir().unwrap();
        let host = Arc::new(HostPlugins::new(data.path()));
        let source = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/host_plugins/issue-attachments");
        let preview = host
            .preview_install(source.to_str().unwrap(), Registry::Npm, None)
            .await
            .unwrap();
        let reviewed = serde_json::to_value(&preview).unwrap();
        let manifest = &reviewed["manifest"];
        let id = manifest["id"].as_str().unwrap().to_owned();
        let method = manifest["contributes"]["attachmentSources"][0]["method"]
            .as_str()
            .unwrap()
            .to_owned();
        host.confirm_install(preview.ticket).unwrap();
        host.apply_async(Mutation::SetEnabled {
            id: id.clone(),
            enabled: true,
            review_acknowledged: false,
            review_fingerprint: None,
        })
        .await
        .unwrap();

        let search_input = |query: &str| json!({ "query": query, "folderId": 42, "conversationId": null, "locale": "es" });
        let output = host
            .call(&id, method.clone(), search_input("  demo-104 "), None)
            .await
            .unwrap();
        assert_eq!(
            output,
            json!({
                "items": [{
                    "id": "issue-104",
                    "identifier": "DEMO-104",
                    "title": "Document the first-run workflow",
                    "subtitle": "Docs · Open",
                    "url": "https://example.com/issues/DEMO-104",
                    "text": "DEMO-104 · Document the first-run workflow\n\nAdd instructions for creating a workspace and opening a first session.",
                    "resourceType": "issue"
                }]
            })
        );
        let output = host
            .call(&id, method.clone(), search_input("docs import"), None)
            .await
            .unwrap();
        assert_eq!(output["items"].as_array().unwrap().len(), 1);
        assert_eq!(output["items"][0]["identifier"], "DEMO-112");
        assert_eq!(
            host.call(&id, method.clone(), search_input("no match"), None)
                .await
                .unwrap(),
            json!({ "items": [] })
        );

        host.apply_async(Mutation::SetEnabled {
            id: id.clone(),
            enabled: false,
            review_acknowledged: false,
            review_fingerprint: None,
        })
        .await
        .unwrap();
        assert!(host
            .call(&id, method, search_input("docs"), None)
            .await
            .is_err());
    }
}
