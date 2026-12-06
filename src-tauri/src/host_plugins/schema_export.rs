use schemars::generate::SchemaSettings;
use serde_json::{json, Value};

use super::Manifest;

/// Export the Serde wire shape from the Rust manifest types. Manifest validation
/// additionally checks references, launch recipes and contribution relationships.
pub fn codeg_plugin_manifest_json_schema() -> Value {
    let mut schema = SchemaSettings::draft2020_12()
        .into_generator()
        .into_root_schema_for::<Manifest>()
        .to_value();
    let definitions = &mut schema["$defs"];

    // The derive generates canonical Serde names. Include accepted legacy aliases.
    for (definition, key, aliases) in [
        ("Contributions", "pluginDetail", &["detailPanel"][..]),
        (
            "Contributions",
            "workspaceBadges",
            &["workspaceRowBadges"][..],
        ),
        ("RpcDefinition", "input", &["inputSchema"][..]),
        ("RpcDefinition", "output", &["outputSchema"][..]),
        ("TypedMethod", "method", &["name", "id"][..]),
        ("BinaryPlatformSpec", "archive", &["url"][..]),
    ] {
        include_aliases(&mut definitions[definition], key, aliases);
    }
    if let Some(events) = definitions
        .get_mut("Event")
        .and_then(|event| event.get_mut("enum"))
        .and_then(Value::as_array_mut)
    {
        events.push(json!("workspace.path.transform"));
    }

    // ACP's persisted custom-agent specs also serve user-defined agents. Plugin
    // providers have a stricter launch contract than the shared storage types.
    for name in [
        "CustomAgentSpec",
        "NpxSpec",
        "UvxSpec",
        "BinaryPlatformSpec",
    ] {
        definitions[name]["additionalProperties"] = json!(false);
    }
    let binary = &mut definitions["BinaryPlatformSpec"];
    binary["properties"]["sha256"] =
        json!({"type":"string", "minLength":64,"maxLength":64,"pattern":"^[A-Fa-f0-9]{64}$"});
    binary["required"] = json!(["cmd", "sha256"]);
    schema
}

fn include_aliases(definition: &mut Value, key: &str, aliases: &[&str]) {
    let property = definition["properties"][key].clone();
    assert!(
        !property.is_null(),
        "missing manifest schema property {key}"
    );
    for alias in aliases {
        definition["properties"][*alias] = property.clone();
    }
    let keys = std::iter::once(key)
        .chain(aliases.iter().copied())
        .collect::<Vec<_>>();
    let required = definition
        .get_mut("required")
        .and_then(Value::as_array_mut)
        .is_some_and(|required| {
            let was_required = required.iter().any(|value| value == key);
            required.retain(|value| value != key);
            was_required
        });
    let mut branches: Vec<_> = keys.iter().map(|name| json!({"required":[name]})).collect();
    if !required {
        branches.push(json!({"not":{"anyOf":branches}}));
    }
    let constraint = json!({"oneOf": branches});
    let object = definition.as_object_mut().expect("manifest schema object");
    object
        .entry("allOf")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .expect("manifest constraints")
        .push(constraint);
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::host_plugins::schema::Schema;

    fn validate_manifests(schema: &Schema, directory: &Path) -> usize {
        let mut count = 0;
        for entry in std::fs::read_dir(directory).unwrap() {
            let entry = entry.unwrap();
            let path = entry.path();
            if entry.file_type().unwrap().is_dir() {
                count += validate_manifests(schema, &path);
            } else if entry.file_name() == "codeg-plugin.json" {
                let text = std::fs::read_to_string(&path).unwrap();
                let manifest = serde_json::from_str::<Manifest>(&text)
                    .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
                manifest
                    .validate()
                    .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
                let source: Value = serde_json::from_str(&text).unwrap();
                assert!(
                    schema.matches(&source),
                    "schema rejected {}",
                    path.display()
                );
                assert!(
                    schema.matches(&serde_json::to_value(manifest).unwrap()),
                    "schema rejected round trip of {}",
                    path.display()
                );
                count += 1;
            }
        }
        count
    }

    #[test]
    fn draft_2020_12_schema_matches_all_examples_and_fixtures() {
        let document = codeg_plugin_manifest_json_schema();
        assert_eq!(
            document["$schema"],
            "https://json-schema.org/draft/2020-12/schema"
        );
        let schema = Schema::compile(&document).expect("generated manifest JSON Schema");
        let backend = Path::new(env!("CARGO_MANIFEST_DIR"));
        for directory in [
            backend.join("../examples/plugins"),
            backend.join("tests/fixtures/host_plugins"),
        ] {
            assert!(
                validate_manifests(&schema, &directory) > 0,
                "{} is empty",
                directory.display()
            );
        }
    }

    #[test]
    fn schema_covers_provider_digest_and_new_wire_fields() {
        let schema = Schema::compile(&codeg_plugin_manifest_json_schema()).unwrap();
        let mut manifest = json!({
            "apiVersion":2, "id":"test.contracts", "name":"Contracts", "version":"1.0.0",
            "server":{"entry":"fixture.mjs", "methods":["run"]}, "client":{"entry":"fixture.html"},
            "contributes":{
                "workspaceBadges":[{"id":"badge","title":"Badge","method":"run"}],
                "timelineRenderers":[{"kind":"note","version":1,"title":"Notes"}],
                "timelineTransformers":[{"id":"transform","itemType":"tool_call","toolNamePrefixes":["mcp__"],
                    "rendererKind":"note","rendererVersion":1,"method":"run"}],
                "acpProviders":[{"id":"fixture-provider","name":"Fixture","distributionKind":"binary",
                    "spec":{"binary":{"linux-x86_64":{"archive":"https://example.com/fixture.tgz","cmd":"./fixture","sha256":"f".repeat(64)}}}}]
            },
            "services":{"requires":[{"service":"test.upstream","providerPluginId":"test.provider"}]},
            "events":{"publishes":[{"name":"test.ready","scope":"session"}]}
        });
        assert!(schema.matches(&manifest));
        assert!(Manifest::parse(&manifest.to_string()).is_ok());
        manifest["contributes"]["acpProviders"][0]["spec"]["binary"]["linux-x86_64"]
            .as_object_mut()
            .unwrap()
            .remove("sha256");
        assert!(!schema.matches(&manifest));
        assert!(Manifest::parse(&manifest.to_string()).is_err());
    }
}
