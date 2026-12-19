//! Launch preparation for DeepSeek Harness through the `dsh` CLI.
//!
//! Codeg starts DeepSeek Harness as `dsh --profile codeg`, so the whole DSH
//! profile under `$DSH_HOME/profiles/codeg` (its packages, `cordis.patch.yml`,
//! plugin patches, model catalog, MCP servers, …) is the configuration the
//! session actually runs with.
//!
//! Two small adaptations keep that profile launchable from codeg:
//!
//! * The profile must mount the ACP app (`@deepseek-ai/dsh-acp-app`). Profiles
//!   created by codeg get a manifest that lists it; an existing profile that
//!   was copied from the Web template has `@deepseek-ai/dsh-web-app`, which
//!   disables the base tool rows (Web composes those per session through agent
//!   presets) and would leave an ACP session tool-less — so the Web bundle is
//!   replaced with the ACP bundle, preserving every other bundle entry.
//! * The ACP app bundle pins its own default model (`deepseek-v4-flash`),
//!   which would ignore a profile's `agent-default-model` entry. A generated
//!   `--patch` overlay points the `acp` row at that default (or the first
//!   `llm-deepseek` catalog model) unless the profile already configures the
//!   `acp` row explicitly.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{json, Value as JsonValue};
use serde_yaml::{Mapping, Value as YamlValue};

const PROFILE_NAME: &str = "codeg";
const BASE_BUNDLE: &str = "@deepseek-ai/dsh-base";
const ACP_BUNDLE: &str = "@deepseek-ai/dsh-acp-app";
const WEB_BUNDLE: &str = "@deepseek-ai/dsh-web-app";
const DEFAULT_PROVIDER: &str = "deepseek-official";
const DEFAULT_MODEL: &str = "deepseek-v4-flash";
const PATCH_ENTRY_ID: &str = "acp";

fn profile_dir() -> PathBuf {
    crate::parsers::deepseek::resolve_dsh_home_dir()
        .join("profiles")
        .join(PROFILE_NAME)
}

fn overlay_path() -> PathBuf {
    crate::parsers::deepseek::resolve_dsh_home_dir()
        .join("deepseek-acp")
        .join("codeg-acp-profile.patch.yml")
}

/// The extra arguments codeg appends after the registry's
/// `--profile codeg` (currently the generated `--patch <file>` overlay, when
/// one is needed).
pub fn prepare_launch() -> Result<Vec<String>, String> {
    let dir = profile_dir();
    ensure_acp_profile(&dir)?;
    let selection = profile_selection();
    let Some(overlay) = build_overlay(&selection) else {
        return Ok(Vec::new());
    };
    let path = overlay_path();
    write_if_changed(&path, &overlay)?;
    Ok(vec![
        "--patch".to_string(),
        path.to_string_lossy().into_owned(),
    ])
}

/// Ensure `$DSH_HOME/profiles/codeg/package.json` boots the ACP app.
fn ensure_acp_profile(dir: &Path) -> Result<(), String> {
    let manifest = dir.join("package.json");
    let raw = match fs::read_to_string(&manifest) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir_all(dir).map_err(|err| {
                format!("could not create the DeepSeek profile directory: {err}")
            })?;
            let manifest = json!({
                "name": "dsh-profile-codeg",
                "private": true,
                "dependencies": {},
                "dsh": { "profile": { "bundles": [BASE_BUNDLE, ACP_BUNDLE] } }
            });
            let body = format!(
                "{}\n",
                serde_json::to_string_pretty(&manifest)
                    .map_err(|err| format!("could not serialize the DeepSeek profile: {err}"))?
            );
            return fs::write(&manifest_path(dir), body)
                .map_err(|err| format!("could not write the DeepSeek profile: {err}"));
        }
        Err(err) => {
            return Err(format!(
                "could not read the DeepSeek profile manifest: {err}"
            ))
        }
    };

    let mut root: JsonValue = serde_json::from_str(&raw).map_err(|err| {
        format!(
            "could not parse the DeepSeek profile manifest {}: {err}",
            manifest.display()
        )
    })?;
    let Some(object) = root.as_object_mut() else {
        return Err("the DeepSeek profile manifest is not a JSON object".to_string());
    };
    let dsh = object
        .entry("dsh".to_string())
        .or_insert_with(|| json!({}));
    let Some(dsh) = dsh.as_object_mut() else {
        return Err("the DeepSeek profile manifest's `dsh` field is not an object".to_string());
    };
    let profile = dsh
        .entry("profile".to_string())
        .or_insert_with(|| json!({}));
    let Some(profile) = profile.as_object_mut() else {
        return Err("the DeepSeek profile manifest's `dsh.profile` is not an object".to_string());
    };
    let bundles = profile
        .entry("bundles".to_string())
        .or_insert_with(|| json!([]));
    let Some(bundles) = bundles.as_array_mut() else {
        return Err("the DeepSeek profile manifest's `dsh.profile.bundles` is not a list".to_string());
    };

    let mut next: Vec<JsonValue> = Vec::with_capacity(bundles.len() + 1);
    let mut has_base = false;
    let mut has_acp = false;
    for bundle in bundles.iter() {
        let name = bundle.as_str();
        if name == Some(BASE_BUNDLE) {
            has_base = true;
        }
        if name == Some(WEB_BUNDLE) {
            // Web disables the base tool rows; an ACP session needs them.
            if !has_acp {
                next.push(json!(ACP_BUNDLE));
                has_acp = true;
            }
            continue;
        }
        if name == Some(ACP_BUNDLE) {
            if has_acp {
                continue;
            }
            has_acp = true;
        }
        next.push(bundle.clone());
    }
    if !has_base {
        next.insert(0, json!(BASE_BUNDLE));
    }
    if !has_acp {
        let position = next
            .iter()
            .position(|bundle| bundle.as_str() == Some(BASE_BUNDLE))
            .map(|index| index + 1)
            .unwrap_or(0);
        next.insert(position, json!(ACP_BUNDLE));
    }

    let changed = *bundles != next;
    if !changed {
        return Ok(());
    }
    *bundles = next;
    let body = format!(
        "{}\n",
        serde_json::to_string_pretty(&root)
            .map_err(|err| format!("could not serialize the DeepSeek profile: {err}"))?
    );
    write_if_changed(&manifest, &body)
}

fn manifest_path(dir: &Path) -> PathBuf {
    dir.join("package.json")
}

/// The selection the profile declares: explicit `acp` config first, then
/// `agent-default-model`, then the first `llm-deepseek.models` entry.
struct ProfileSelection {
    provider: String,
    model: String,
    acp_explicit: bool,
    configured: bool,
}

fn profile_selection() -> ProfileSelection {
    let home = crate::parsers::deepseek::resolve_dsh_home_dir();
    let mut explicit: Option<(String, String)> = None;
    let mut default: Option<(String, String)> = None;
    let mut first_model: Option<String> = None;
    // DSH applies the profile patch layer first, then the home-level one.
    for path in [
        home.join("profiles").join(PROFILE_NAME).join("cordis.patch.yml"),
        home.join("cordis.patch.yml"),
    ] {
        let Ok(raw) = fs::read_to_string(&path) else {
            continue;
        };
        let Ok(YamlValue::Sequence(entries)) = serde_yaml::from_str::<YamlValue>(&raw) else {
            continue;
        };
        for entry in entries {
            let Some(map) = entry.as_mapping() else {
                continue;
            };
            let id = map.get(yaml_key("id")).and_then(YamlValue::as_str);
            let config = map
                .get(yaml_key("config"))
                .and_then(YamlValue::as_mapping);
            match id {
                Some("agent-default-model") => {
                    if let Some(pair) = config.and_then(provider_model) {
                        default = Some(pair);
                    }
                }
                Some(PATCH_ENTRY_ID) => {
                    if config.is_some_and(|config| {
                        yaml_string(config, "model").is_some()
                            || yaml_string(config, "provider").is_some()
                    }) {
                        let provider = config
                            .and_then(|config| yaml_string(config, "provider"))
                            .unwrap_or_else(|| DEFAULT_PROVIDER.to_string());
                        let model = config
                            .and_then(|config| yaml_string(config, "model"))
                            .unwrap_or_else(|| DEFAULT_MODEL.to_string());
                        explicit = Some((provider, model));
                    }
                }
                Some("llm-deepseek") => {
                    if let Some(config) = config {
                        if let Some(first) = config
                            .get(yaml_key("models"))
                            .and_then(YamlValue::as_sequence)
                            .and_then(|models| models.first())
                            .and_then(YamlValue::as_mapping)
                            .and_then(|model| yaml_string(model, "id"))
                        {
                            first_model = Some(first);
                        }
                    }
                }
                _ => {}
            }
        }
    }

    if let Some((provider, model)) = explicit {
        return ProfileSelection {
            provider,
            model,
            acp_explicit: true,
            configured: true,
        };
    }
    if let Some((provider, model)) = default {
        return ProfileSelection {
            provider,
            model,
            acp_explicit: false,
            configured: true,
        };
    }
    if let Some(model) = first_model {
        return ProfileSelection {
            provider: DEFAULT_PROVIDER.to_string(),
            model,
            acp_explicit: false,
            configured: true,
        };
    }
    ProfileSelection {
        provider: DEFAULT_PROVIDER.to_string(),
        model: DEFAULT_MODEL.to_string(),
        acp_explicit: false,
        configured: false,
    }
}

fn build_overlay(selection: &ProfileSelection) -> Option<String> {
    if !selection.configured || selection.acp_explicit {
        return None;
    }
    let mut config = Mapping::new();
    config.insert(
        yaml_key("provider"),
        YamlValue::String(selection.provider.clone()),
    );
    config.insert(
        yaml_key("model"),
        YamlValue::String(selection.model.clone()),
    );
    let mut entry = Mapping::new();
    entry.insert(
        yaml_key("id"),
        YamlValue::String(PATCH_ENTRY_ID.to_string()),
    );
    entry.insert(yaml_key("config"), YamlValue::Mapping(config));
    serde_yaml::to_string(&YamlValue::Sequence(vec![YamlValue::Mapping(entry)])).ok()
}

fn yaml_key(key: &str) -> YamlValue {
    YamlValue::String(key.to_string())
}

fn yaml_string(map: &Mapping, key: &str) -> Option<String> {
    map.get(yaml_key(key))
        .and_then(YamlValue::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string)
}

fn provider_model(config: &Mapping) -> Option<(String, String)> {
    let provider = yaml_string(config, "provider")?;
    let model = yaml_string(config, "model")?;
    Some((provider, model))
}

fn write_if_changed(path: &Path, content: &str) -> Result<(), String> {
    if fs::read_to_string(path).ok().as_deref() == Some(content) {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|err| {
            format!("could not create the DeepSeek profile directory: {err}")
        })?;
    }
    let temp = path.with_file_name(format!(
        ".{}.codeg-{}.tmp",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("patch.yml"),
        std::process::id()
    ));
    if let Err(err) = fs::write(&temp, content) {
        let _ = fs::remove_file(&temp);
        return Err(format!("could not write the DeepSeek profile patch: {err}"));
    }
    if let Err(err) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(format!("could not store the DeepSeek profile patch: {err}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_manifest_gains_the_acp_bundle_and_loses_the_web_one() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::write(
            dir.path().join("package.json"),
            r#"{
  "dependencies": { "extra": "1.0.0" },
  "dsh": { "profile": { "bundles": [
    "@deepseek-ai/dsh-base",
    "@deepseek-ai/dsh-web-app",
    "@deepseek-ai/dsh-experimental-tool-worktree"
  ] } },
  "name": "custom"
}
"#,
        )
        .expect("write");

        ensure_acp_profile(dir.path()).expect("normalize");
        let raw = fs::read_to_string(dir.path().join("package.json")).expect("read");
        let root: JsonValue = serde_json::from_str(&raw).expect("parse");
        let bundles = root["dsh"]["profile"]["bundles"]
            .as_array()
            .expect("bundles");
        let names: Vec<&str> = bundles.iter().filter_map(JsonValue::as_str).collect();
        assert_eq!(
            names,
            vec![
                BASE_BUNDLE,
                ACP_BUNDLE,
                "@deepseek-ai/dsh-experimental-tool-worktree"
            ]
        );
        assert_eq!(root["dependencies"]["extra"], "1.0.0");
        assert_eq!(root["name"], "custom");

        // A second run is a no-op.
        let before = raw;
        ensure_acp_profile(dir.path()).expect("normalize again");
        assert_eq!(fs::read_to_string(dir.path().join("package.json")).expect("read"), before);
    }

    #[test]
    fn profile_manifest_is_created_when_missing() {
        let root = tempfile::tempdir().expect("tempdir");
        let dir = root.path().join("profiles").join("codeg");
        ensure_acp_profile(&dir).expect("create");
        let raw = fs::read_to_string(dir.join("package.json")).expect("read");
        let root: JsonValue = serde_json::from_str(&raw).expect("parse");
        let names: Vec<&str> = root["dsh"]["profile"]["bundles"]
            .as_array()
            .expect("bundles")
            .iter()
            .filter_map(JsonValue::as_str)
            .collect();
        assert_eq!(names, vec![BASE_BUNDLE, ACP_BUNDLE]);
    }

    #[test]
    fn overlay_points_acp_at_the_profiles_default_model() {
        let selection = ProfileSelection {
            provider: "deepseek-official".to_string(),
            model: "grok-4.7".to_string(),
            acp_explicit: false,
            configured: true,
        };
        let yaml = build_overlay(&selection).expect("overlay");
        let parsed: YamlValue = serde_yaml::from_str(&yaml).expect("parses");
        let entries = parsed.as_sequence().expect("sequence");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["id"], "acp");
        assert_eq!(entries[0]["config"]["provider"], "deepseek-official");
        assert_eq!(entries[0]["config"]["model"], "grok-4.7");

        // An explicit acp row or an unconfigured profile needs no overlay.
        let explicit = ProfileSelection {
            acp_explicit: true,
            ..ProfileSelection { provider: "p".into(), model: "m".into(), acp_explicit: true, configured: true }
        };
        assert!(build_overlay(&explicit).is_none());
        let unconfigured = ProfileSelection {
            provider: DEFAULT_PROVIDER.into(),
            model: DEFAULT_MODEL.into(),
            acp_explicit: false,
            configured: false,
        };
        assert!(build_overlay(&unconfigured).is_none());
    }
}
