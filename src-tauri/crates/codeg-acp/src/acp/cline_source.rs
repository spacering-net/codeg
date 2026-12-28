//! What a Cline launch on a model provider of codeg's runs on (3.0.77).
//!
//! Cline knows the providers of a pair of files: which there are and the one
//! in use in `providers.json`, and beside it the models of each in
//! `models.json`. `CLINE_PROVIDER_SETTINGS_PATH` says where they are. So a
//! source of codeg's provider has a pair of its own, in a folder codeg makes
//! for it, and the user's stay as they are, conversations included: those are
//! in the data folder, which is the same.
//!
//! The launch's environment holds what the files say ([`FILES_VAR`]). They are
//! written when an agent starts ([`write_files`]), and only its process is
//! pointed at them (`dialect::cline`): everything else, codeg's own settings
//! page among it, goes on reading the user's.
//!
//! The key is in neither. It goes by `CLINE_API_KEY`, which Cline takes for
//! the provider it runs on.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::acp::model_capacity;
use crate::acp::opencode_source::package_and_url;
use crate::acp::provider_binding::{models_and_first, LaunchProvider, ResolvedBinding};
use crate::commands::mcp_engine::fsio;
use crate::models::agent::AgentType;
use crate::models::model_provider::ProviderProtocol;

/// The [`Files`] of the launch, as JSON: for codeg to read, never the agent's.
pub(crate) const FILES_VAR: &str = "CODEG_CLINE_FILES";

/// Where Cline reads its providers from.
pub(crate) const SETTINGS_PATH_VAR: &str = "CLINE_PROVIDER_SETTINGS_PATH";

/// The window of a model nobody says it of, as Cline itself writes it down for
/// one that isn't in its catalogue.
const CONTEXT_WINDOW: u64 = 128_000;

/// The two files of a source, but for the time of writing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Files {
    /// The folder codeg makes for the source. Cline takes a file at
    /// `<folder>/settings/providers.json` for that of a data folder and brings
    /// in what older versions left in it. At any other place it would bring in
    /// what they left in the user's, keys included.
    folder: PathBuf,
    providers: Value,
    models: Value,
}

impl Files {
    /// Those `env` says; `None` for a launch on anything but a provider.
    pub(crate) fn of(env: &BTreeMap<String, String>) -> Option<Self> {
        serde_json::from_str(env.get(FILES_VAR)?).ok()
    }

    /// Where `providers.json` is.
    pub(crate) fn settings_path(&self) -> PathBuf {
        settings_path_in(&self.folder)
    }
}

fn settings_path_in(folder: &Path) -> PathBuf {
    folder.join("settings").join("providers.json")
}

/// Whether codeg makes a folder for a source of `kind` that runs on a model
/// provider in the folder of the kind's own settings.
pub(crate) fn has_folder(kind: AgentType) -> bool {
    kind == AgentType::Cline
}

/// Have a launch run on a model provider of codeg's, with the source's files
/// in `folder`.
pub(crate) fn run_on_provider(
    env: &mut BTreeMap<String, String>,
    binding: &ResolvedBinding,
    default_model: Option<&str>,
    folder: &Path,
) {
    let mut set = |name: &str, value: &str| {
        env.insert(name.to_string(), value.to_string());
    };
    set("CLINE_PROVIDER", &binding.id);
    set("CLINE_API_KEY", &binding.api_key);
    // Cline runs its turns in a process it leaves behind for the next start in
    // the same data folder, which knows the providers of the first one only: a
    // turn for another ends with nothing said. This keeps them to the launch.
    set("CLINE_SESSION_BACKEND_MODE", "local");
    let Some((models, first)) = models_and_first(binding, default_model) else {
        return;
    };
    set("CLINE_MODEL", &first.id);

    let id = &binding.id;
    // Cline goes by `client`; without it Messages and Gemini go out as Chat
    // Completions. Each file has both.
    let (protocol, client) = match binding.protocol {
        ProviderProtocol::OpenaiResponses => ("openai-responses", "openai"),
        ProviderProtocol::OpenaiChat => ("openai-chat", "openai-compatible"),
        ProviderProtocol::AnthropicMessages => ("anthropic", "anthropic"),
        ProviderProtocol::Gemini => ("gemini", "gemini"),
    };
    // Cline wants the version in the address, as OpenCode does.
    let (_, base_url) = package_and_url(binding.protocol, &binding.base_url);
    let entries: Map<String, Value> = models
        .iter()
        .map(|model| {
            let window = model
                .context_window
                .or_else(|| model_capacity::context_window(&model.id))
                .unwrap_or(CONTEXT_WINDOW);
            let entry = json!({
                "id": model.id,
                "name": model.name.as_ref().unwrap_or(&model.id),
                "contextWindow": window,
                "maxInputTokens": window,
                "capabilities": ["streaming", "tools", "images"],
            });
            (model.id.clone(), entry)
        })
        .collect();
    let files = Files {
        folder: folder.to_path_buf(),
        providers: json!({
            "version": 1,
            "modes": {},
            "lastUsedProvider": id,
            "providers": {id: {
                "settings": {
                    "provider": id,
                    "model": first.id,
                    "baseUrl": base_url,
                    "protocol": protocol,
                    "client": client,
                },
                "tokenSource": "manual",
            }},
        }),
        models: json!({
            "version": 1,
            "providers": {id: {
                "provider": {
                    "name": binding.name,
                    "baseUrl": base_url,
                    "defaultModelId": first.id,
                    "protocol": protocol,
                    "client": client,
                    "capabilities": ["tools", "reasoning"],
                },
                "models": entries,
            }},
        }),
    };
    if let Ok(files) = serde_json::to_string(&files) {
        set(FILES_VAR, &files);
    }
    LaunchProvider {
        name: binding.name.clone(),
        model: first.id,
    }
    .tell(env);
}

/// Write the files the launch with `env` runs on, when it has some of its own,
/// into the `folder` of its source. Two starts of a source write the same, each
/// file in one step.
pub(crate) fn write_files(env: &BTreeMap<String, String>, folder: &Path) -> std::io::Result<()> {
    let Some(mut files) = Files::of(env) else {
        return Ok(());
    };
    // Without a time to each entry Cline takes the whole file for empty.
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let providers = files.providers.get_mut("providers").and_then(Value::as_object_mut);
    for provider in providers.into_iter().flat_map(Map::values_mut) {
        if let Some(entry) = provider.as_object_mut() {
            entry.insert("updatedAt".to_string(), json!(now));
        }
    }
    let path = settings_path_in(folder);
    // The models first: Cline looks for the provider's there.
    fsio::write_atomic(&path.with_file_name("models.json"), &text_of(&files.models)?)?;
    fsio::write_atomic(&path, &text_of(&files.providers)?)
}

fn text_of(value: &Value) -> serde_json::Result<Vec<u8>> {
    let mut text = serde_json::to_vec_pretty(value)?;
    text.push(b'\n');
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::model_provider::ProviderModelEntry;

    fn binding(protocol: ProviderProtocol, base_url: &str) -> ResolvedBinding {
        ResolvedBinding {
            id: "codeg-0123456789".to_string(),
            name: "My gateway".to_string(),
            protocol,
            base_url: base_url.to_string(),
            api_key: "sk-secret".to_string(),
            model: Some("m2".to_string()),
            models: vec![ProviderModelEntry {
                id: "m1".to_string(),
                name: Some("Model One".to_string()),
                context_window: Some(400_000),
            }],
        }
    }

    /// The shapes are those of the recordings
    /// (`tests/recordings/cline/3.0.77/provider-*`): one wrong field, and
    /// Cline takes the file for empty.
    #[test]
    fn a_source_has_a_pair_of_files_of_its_own() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("cline@gw");
        let mut env = BTreeMap::new();
        let gateway = binding(ProviderProtocol::OpenaiChat, "https://gw.example/v1/");
        run_on_provider(&mut env, &gateway, None, &folder);
        assert_eq!(env["CLINE_PROVIDER"], gateway.id);
        assert_eq!(env["CLINE_API_KEY"], "sk-secret");
        assert_eq!(env["CLINE_MODEL"], "m2");
        assert_eq!(env["CLINE_SESSION_BACKEND_MODE"], "local");
        // Codeg reads the user's own file by this one.
        assert!(!env.contains_key(SETTINGS_PATH_VAR));
        assert!(!env[FILES_VAR].contains("sk-secret"));
        let runs_on = LaunchProvider::of(&env).expect("a provider");
        assert_eq!((runs_on.name.as_str(), runs_on.model.as_str()), ("My gateway", "m2"));
        assert!(!folder.exists(), "only a start writes");

        write_files(&env, &folder).unwrap();
        let path = Files::of(&env).expect("files").settings_path();
        assert_eq!(path, folder.join("settings").join("providers.json"));
        let read = |path: &Path| -> (String, Value) {
            let text = std::fs::read_to_string(path).unwrap();
            let value = serde_json::from_str(&text).unwrap();
            (text, value)
        };
        let (text, mut providers) = read(&path);
        assert!(!text.contains("sk-secret"));
        let entry = &mut providers["providers"][&gateway.id];
        let written = entry.as_object_mut().unwrap().remove("updatedAt").unwrap();
        let written = written.as_str().unwrap();
        assert!(chrono::DateTime::parse_from_rfc3339(written).is_ok(), "{written}");
        assert!(written.ends_with('Z'), "{written}");
        assert_eq!(
            providers,
            json!({
                "version": 1,
                "modes": {},
                "lastUsedProvider": "codeg-0123456789",
                "providers": {"codeg-0123456789": {
                    "settings": {
                        "provider": "codeg-0123456789",
                        "model": "m2",
                        "baseUrl": "https://gw.example/v1",
                        "protocol": "openai-chat",
                        "client": "openai-compatible",
                    },
                    "tokenSource": "manual",
                }},
            })
        );
        let (text, models) = read(&path.with_file_name("models.json"));
        assert!(!text.contains("sk-secret"));
        let capabilities = json!(["streaming", "tools", "images"]);
        assert_eq!(
            models,
            json!({
                "version": 1,
                "providers": {"codeg-0123456789": {
                    "provider": {
                        "name": "My gateway",
                        "baseUrl": "https://gw.example/v1",
                        "defaultModelId": "m2",
                        "protocol": "openai-chat",
                        "client": "openai-compatible",
                        "capabilities": ["tools", "reasoning"],
                    },
                    "models": {
                        "m1": {
                            "id": "m1",
                            "name": "Model One",
                            "contextWindow": 400_000,
                            "maxInputTokens": 400_000,
                            "capabilities": capabilities,
                        },
                        "m2": {
                            "id": "m2",
                            "name": "m2",
                            "contextWindow": CONTEXT_WINDOW,
                            "maxInputTokens": CONTEXT_WINDOW,
                            "capabilities": capabilities,
                        },
                    },
                }},
            })
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&folder).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700);
        }
    }

    #[test]
    fn each_format_has_its_client_and_address() {
        use ProviderProtocol::{AnthropicMessages, Gemini, OpenaiChat, OpenaiResponses};
        for (format, url, protocol, client, base_url) in [
            (
                OpenaiResponses,
                "https://gw.example/v1",
                "openai-responses",
                "openai",
                "https://gw.example/v1",
            ),
            (
                OpenaiChat,
                "https://gw.example/v1",
                "openai-chat",
                "openai-compatible",
                "https://gw.example/v1",
            ),
            (
                AnthropicMessages,
                "https://gw.example/anthropic/",
                "anthropic",
                "anthropic",
                "https://gw.example/anthropic/v1",
            ),
            (
                Gemini,
                "https://gw.example",
                "gemini",
                "gemini",
                "https://gw.example/v1beta",
            ),
        ] {
            let mut env = BTreeMap::new();
            run_on_provider(&mut env, &binding(format, url), None, Path::new("/f"));
            let files = Files::of(&env).expect("files");
            let id = "codeg-0123456789";
            let settings = &files.providers["providers"][id]["settings"];
            for of in [settings, &files.models["providers"][id]["provider"]] {
                assert_eq!(of["protocol"], protocol, "{format}");
                assert_eq!(of["client"], client, "{format}");
                assert_eq!(of["baseUrl"], base_url, "{format}");
            }
        }
    }

    #[test]
    fn a_launch_on_anything_else_writes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = tmp.path().join("cline");
        write_files(&BTreeMap::new(), &folder).unwrap();
        assert!(!folder.exists());
        assert_eq!(Files::of(&BTreeMap::new()), None);
    }
}
