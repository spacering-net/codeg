//! What a launch by v0.60.0 ran on: the environment it made, and what the
//! agent's CLI did with it beside its own files.
//!
//! A launch took the variables saved for the agent (`agent_setting.env_json`),
//! laid what Codeg read from the CLI's settings over them, then the address
//! and key of the model provider picked for the agent. Codeg's own
//! environment was underneath. The rules of the CLIs are the ones
//! `sources::own` reads their settings by.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use serde_json::Value;

use super::codex;
use crate::acp::claude_model_picker as picker;
use crate::agents::resolver::CLAUDE_ROUTED_VARS;
use crate::models::agent::AgentType;
use crate::models::model_provider::ProviderProtocol;

pub(super) type Env = BTreeMap<String, String>;

const CLAUDE_URL: &str = "https://api.anthropic.com";
const CLAUDE_API_KEY: &str = "ANTHROPIC_API_KEY";
const CLAUDE_OAUTH_TOKEN: &str = "CLAUDE_CODE_OAUTH_TOKEN";
/// `CLAUDE_CODE_USE_BEDROCK` and the others: a cloud's credentials are used.
const CLAUDE_CLOUD_PREFIX: &str = "CLAUDE_CODE_USE_";
/// The model settings of a Claude provider, and the variable each went in.
const CLAUDE_SLOTS: &[(&str, &str)] = &[
    ("main", "ANTHROPIC_MODEL"),
    ("reasoning", "ANTHROPIC_REASONING_MODEL"),
    ("haiku", "ANTHROPIC_DEFAULT_HAIKU_MODEL"),
    ("sonnet", "ANTHROPIC_DEFAULT_SONNET_MODEL"),
    ("opus", "ANTHROPIC_DEFAULT_OPUS_MODEL"),
    ("fable", "ANTHROPIC_DEFAULT_FABLE_MODEL"),
    ("customOption", "ANTHROPIC_CUSTOM_MODEL_OPTION"),
    ("customOptionName", "ANTHROPIC_CUSTOM_MODEL_OPTION_NAME"),
    (
        "customOptionDescription",
        "ANTHROPIC_CUSTOM_MODEL_OPTION_DESCRIPTION",
    ),
];

const GEMINI_URL: &str = "https://generativelanguage.googleapis.com";
/// The sign-in types of Gemini CLI that use the variables' key and address.
const GEMINI_KEYED: [&str; 2] = ["gemini-api-key", "gateway"];
/// Vertex AI, and Google Cloud's sign-in.
const GEMINI_CLOUD_SWITCHES: [&str; 2] = ["GOOGLE_GENAI_USE_VERTEXAI", "GOOGLE_GENAI_USE_GCA"];

const AGY_PREFIX: &str = "AGY_LLM_GATEWAY_";
const AGY_WIRE: &str = "AGY_LLM_GATEWAY_WIRE_PROTOCOL";
const AGY_MODELS: &str = "AGY_LLM_GATEWAY_MODELS";
const AGY_HEADERS: &str = "AGY_LLM_GATEWAY_HEADERS";

const DEEPSEEK_URL: &str = "https://api.deepseek.com/anthropic";

/// The variables an agent's launch took an address, a key and a model in.
pub(super) struct Names {
    pub url: &'static str,
    pub key: &'static str,
    pub model: &'static str,
}

/// [`Names`] of the agents v0.60.0 could run on a model provider; `None` for
/// any other.
pub(super) fn names(kind: AgentType) -> Option<Names> {
    let (url, key, model) = match kind {
        AgentType::ClaudeCode => ("ANTHROPIC_BASE_URL", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_MODEL"),
        AgentType::Codex => ("OPENAI_BASE_URL", "OPENAI_API_KEY", "OPENAI_MODEL"),
        AgentType::Gemini => ("GOOGLE_GEMINI_BASE_URL", "GEMINI_API_KEY", "GEMINI_MODEL"),
        AgentType::Antigravity => (
            "AGY_LLM_GATEWAY_URL",
            "AGY_LLM_GATEWAY_API_KEY",
            "AGY_ACP_DEFAULT_MODEL",
        ),
        AgentType::DeepSeek => ("DEEPSEEK_BASE_URL", "DEEPSEEK_API_KEY", "DEEPSEEK_ACP_MODEL"),
        _ => return None,
    };
    Some(Names { url, key, model })
}

/// Whether `name` goes along with an address and key of `kind`: when those
/// leave the agent's variables, it does too, or it would be left for the
/// CLI's own login.
pub(super) fn goes_along(kind: AgentType, name: &str) -> bool {
    match kind {
        AgentType::ClaudeCode => {
            CLAUDE_SLOTS.iter().any(|(_, var)| *var == name)
                || (CLAUDE_ROUTED_VARS.contains(&name)
                    && name != CLAUDE_OAUTH_TOKEN
                    && !name.starts_with(CLAUDE_CLOUD_PREFIX))
        }
        AgentType::Antigravity => {
            name.starts_with(AGY_PREFIX) || names(kind).is_some_and(|n| n.model == name)
        }
        _ => names(kind).is_some_and(|n| [n.url, n.key, n.model].contains(&name)),
    }
}

/// Whether `name` is a key of `kind`.
fn is_key(kind: AgentType, name: &str) -> bool {
    is_route(kind, name) && names(kind).is_some_and(|n| n.url != name)
}

/// Whether `name` is the address or a key of `kind`.
pub(super) fn is_route(kind: AgentType, name: &str) -> bool {
    names(kind).is_some_and(|n| [n.url, n.key].contains(&name))
        || (kind == AgentType::ClaudeCode && name == CLAUDE_API_KEY)
}

/// An address and a key.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Endpoint {
    pub protocol: ProviderProtocol,
    pub base_url: String,
    /// Empty: it was used without one.
    pub key: String,
    /// Claude Code sent the key as an API key, not as a bearer token.
    pub as_api_key: bool,
}

// Hand-written so the key never reaches a log line or a panic message.
impl fmt::Debug for Endpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Endpoint")
            .field("protocol", &self.protocol)
            .field("base_url", &self.base_url)
            .field("as_api_key", &self.as_api_key)
            .finish_non_exhaustive()
    }
}

impl Endpoint {
    /// The same service with the same key.
    pub fn is(&self, other: &Endpoint) -> bool {
        self.protocol == other.protocol
            && same_url(&self.base_url, &other.base_url)
            && self.key == other.key
    }
}

pub(super) fn same_url(a: &str, b: &str) -> bool {
    a.trim().trim_end_matches('/') == b.trim().trim_end_matches('/')
}

/// `value` turns a switch on.
fn is_on(value: &str) -> bool {
    let value = value.to_ascii_lowercase();
    !matches!(value.as_str(), "0" | "false" | "no" | "off")
}

/// This computer, as far as a launch depends on it. Tests have one of their
/// own.
pub(super) struct Host {
    pub home: PathBuf,
    /// Codeg's environment, which every agent inherited.
    pub vars: Env,
}

impl Host {
    pub fn this() -> Option<Self> {
        let vars = std::env::vars_os()
            .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
            .collect();
        Some(Self {
            home: dirs::home_dir()?,
            vars,
        })
    }

    /// The directory `var` names for an agent started with `env`, else
    /// `default` in its home.
    pub fn dir(&self, env: &Env, var: &str, default: &str) -> PathBuf {
        let named = env.get(var).or_else(|| self.vars.get(var));
        match named.map(|dir| dir.trim()).filter(|dir| !dir.is_empty()) {
            Some(dir) => PathBuf::from(dir),
            None => self.home_with(env).join(default),
        }
    }

    fn home_with(&self, env: &Env) -> PathBuf {
        let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
        match env.get(var).filter(|dir| !dir.trim().is_empty()) {
            Some(dir) => PathBuf::from(dir),
            None => self.home.clone(),
        }
    }
}

/// What besides the database decided what an agent ran on. Empty for a
/// database of another computer.
#[derive(Default)]
pub(super) struct Terminal {
    /// Codeg's environment.
    process: Env,
    /// What the CLI's files say, by the variable each stands for; blank where
    /// they set one to nothing.
    files: Env,
    /// The CLI takes them before the variables of a launch.
    files_first: bool,
    /// They pick something the variables don't change: a Google login, a key
    /// under another name.
    elsewhere: bool,
    /// Claude Code: a command gives the key.
    helper: bool,
    /// What Codeg took from the CLI's settings into a launch, where the CLI
    /// itself reads no such thing.
    codeg_only: Env,
    pub codex: Option<codex::Files>,
}

impl Terminal {
    pub fn read(kind: AgentType, env: &Env, host: &Host) -> Self {
        let mut out = Self {
            process: host.vars.clone(),
            ..Self::default()
        };
        match kind {
            AgentType::ClaudeCode => out.read_claude(env, host),
            AgentType::Codex => {
                let files = codex::Files::read(&host.dir(env, "CODEX_HOME", ".codex"));
                out.files = files.as_variables();
                out.files_first = true;
                out.codex = Some(files);
            }
            AgentType::Gemini => out.read_gemini(env, host),
            AgentType::Antigravity => out.read_antigravity(env, host),
            AgentType::DeepSeek => out.read_deepseek(env, host),
            AgentType::Qoder => {
                let dir = host.dir(env, "QODER_CONFIG_DIR", ".qoder");
                out.files = env_of(&json(&dir.join("settings.json")));
                out.files_first = true;
            }
            _ => {}
        }
        out
    }

    /// The `env` of `settings.json` wins over the environment, a blank value
    /// too. Codeg always read the one in the home directory.
    fn read_claude(&mut self, env: &Env, host: &Host) {
        let settings = json(&host.dir(env, "CLAUDE_CONFIG_DIR", ".claude").join("settings.json"));
        self.files = env_of(&settings);
        self.files_first = true;
        self.helper = settings
            .get("apiKeyHelper")
            .and_then(Value::as_str)
            .is_some_and(|helper| !helper.trim().is_empty());
        let read = json(&host.home.join(".claude").join("settings.json"));
        self.codeg_only = taken_by_codeg(AgentType::ClaudeCode, read);
    }

    /// Gemini CLI reads no `env` from its settings: that was Codeg's own way
    /// to keep one. It reads `.env`, after the environment.
    fn read_gemini(&mut self, env: &Env, host: &Host) {
        let dir = host.dir(env, "GEMINI_CLI_HOME", "").join(".gemini");
        let settings = text(&dir.join("settings.json"))
            .and_then(|raw| crate::acp::opencode_config::parse(&raw).ok())
            .unwrap_or_default();
        self.elsewhere = settings
            .pointer("/security/auth/selectedType")
            .or_else(|| settings.get("selectedAuthType"))
            .and_then(Value::as_str)
            .is_some_and(|selected| !GEMINI_KEYED.contains(&selected));
        self.files = text(&dir.join(".env")).map_or_else(Env::new, |raw| dotenv(&raw));
        let read = json(&host.home.join(".gemini").join("settings.json"));
        self.codeg_only = taken_by_codeg(AgentType::Gemini, read);
    }

    /// `config/config.json` can name a gateway; the environment comes first,
    /// but for what only Codeg's own has: a launch never passed that on.
    fn read_antigravity(&mut self, env: &Env, host: &Host) {
        self.process.retain(|name, _| !name.starts_with(AGY_PREFIX));
        let dir = host.dir(env, "GEMINI_HOME", ".gemini");
        let config = json(&dir.join("config").join("config.json"));
        let gateway = config.get("gateway").unwrap_or(&Value::Null);
        let off = gateway.get("enabled").and_then(Value::as_bool) == Some(false);
        let names = [
            ("url", "AGY_LLM_GATEWAY_URL"),
            ("apiKey", "AGY_LLM_GATEWAY_API_KEY"),
            ("wireProtocol", AGY_WIRE),
        ];
        for (field, var) in names {
            if off && field == "url" {
                continue;
            }
            if let Some(value) = gateway.get(field).and_then(Value::as_str) {
                self.files.insert(var.to_owned(), value.to_owned());
            }
        }
    }

    /// The key DeepSeek stored and the address in its settings win over the
    /// environment. `apiKeyEnv` names another variable for the key.
    fn read_deepseek(&mut self, env: &Env, host: &Host) {
        let dir = host.dir(env, "DSH_HOME", ".dsh");
        let settings = [
            yaml(&dir.join("deepseek-acp").join("settings.yaml")),
            yaml(&dir.join("settings.yaml")),
        ];
        let setting = |name: &str| {
            settings
                .iter()
                .find_map(|file| yaml_text(file.get("llm-deepseek")?.get(name)))
        };
        self.files_first = true;
        self.elsewhere = setting("apiKeyEnv").is_some_and(|name| name != "DEEPSEEK_API_KEY");
        let keys = yaml(&dir.join(".credentials.yaml"));
        let stored = yaml_text(keys.get("refs").and_then(|refs| refs.get("DEEPSEEK_API_KEY")));
        if let Some(key) = stored {
            self.files.insert("DEEPSEEK_API_KEY".to_owned(), key);
        }
        if let Some(url) = setting("baseURL") {
            self.files.insert("DEEPSEEK_BASE_URL".to_owned(), url);
        }
    }

    /// The CLI's files say the same as `value`, so a copy of it Codeg saved
    /// only gets in the way once they change.
    pub fn says(&self, name: &str, value: &str) -> bool {
        self.files_first
            && self
                .files
                .get(name)
                .is_some_and(|there| there.trim() == value.trim())
    }

    /// The CLI takes `name` from its files, whatever a launch gives it.
    pub fn names(&self, name: &str) -> bool {
        self.files_first
            && self.files.get(name).is_some_and(|value| !value.trim().is_empty())
    }

    /// Every agent gets `value` in `name` from Codeg's environment.
    pub fn inherits(&self, name: &str, value: &str) -> bool {
        self.process.get(name).is_some_and(|there| there.trim() == value)
    }

    /// `name` as an agent with `env` of its own has it.
    pub fn variable(&self, env: &Env, name: &str) -> Option<String> {
        let value = env.get(name).or_else(|| self.process.get(name))?.trim();
        (!value.is_empty()).then(|| value.to_owned())
    }
}

/// Where `kind`'s CLI ends up without Codeg, but for `env`, which it gets in
/// any case. Gemini CLI reads its `.env` only in folders it trusts, so for it
/// the environment alone has to say.
pub(super) fn by_itself(kind: AgentType, env: Env, terminal: &Terminal) -> Option<Endpoint> {
    let environment = Terminal {
        process: terminal.process.clone(),
        ..Terminal::default()
    };
    let says = match kind {
        AgentType::Gemini => &environment,
        _ => terminal,
    };
    let launch = Launch::own(env, says);
    launch.endpoint(kind, None)
}

/// The environment of a launch, with the files of its CLI beside it.
pub(super) struct Launch<'a> {
    vars: Env,
    terminal: &'a Terminal,
}

impl<'a> Launch<'a> {
    /// v0.60.0's: `env` saved for the agent, and `bound`, the model provider
    /// picked for it.
    pub fn before(
        kind: AgentType,
        env: &Env,
        bound: Option<&Endpoint>,
        terminal: &'a Terminal,
    ) -> Self {
        let mut vars = env.clone();
        vars.extend(terminal.codeg_only.clone());
        if let (Some(names), Some(bound)) = (names(kind), bound) {
            vars.insert(names.url.to_owned(), bound.base_url.clone());
            // A provider without a key left the one there was.
            if !bound.key.is_empty() || kind == AgentType::Antigravity {
                vars.insert(names.key.to_owned(), bound.key.clone());
            }
            if kind == AgentType::Antigravity {
                vars.insert(AGY_WIRE.to_owned(), agy_wire(bound.protocol).to_owned());
            }
        }
        Self { vars, terminal }
    }

    /// One on the CLI's own settings, with `env` saved for the agent.
    pub fn own(env: Env, terminal: &'a Terminal) -> Self {
        Self {
            vars: env,
            terminal,
        }
    }

    /// The value in effect; `None` for a blank one, which every CLI takes for
    /// not set.
    pub fn get(&self, name: &str) -> Option<&str> {
        let file = self.terminal.files.get(name);
        let given = self.vars.get(name).or_else(|| self.terminal.process.get(name));
        let value = if self.terminal.files_first {
            file.or(given)
        } else {
            given.or(file)
        };
        value.map(|value| value.trim()).filter(|value| !value.is_empty())
    }

    /// Whether Codeg gave it an address or a key at all.
    pub fn was_given_one(&self, kind: AgentType) -> bool {
        self.vars
            .iter()
            .any(|(name, value)| is_route(kind, name) && !value.trim().is_empty())
    }

    /// Whether it had `key` from Codeg's environment alone: nothing saved in
    /// Codeg holds it.
    pub fn inherited_key(&self, kind: AgentType, key: &str) -> bool {
        let in_vars = |vars: &Env| {
            vars.iter().any(|(name, value)| is_key(kind, name) && value.trim() == key)
        };
        !key.is_empty() && in_vars(&self.terminal.process) && !in_vars(&self.vars)
    }

    /// The address and key it ran on. `None`: only the CLI itself can say
    /// them (a login, a cloud, a helper command, two keys at once).
    pub fn endpoint(&self, kind: AgentType, bound: Option<&Endpoint>) -> Option<Endpoint> {
        match kind {
            AgentType::ClaudeCode => self.claude(bound),
            AgentType::Gemini => self.gemini(bound),
            AgentType::Antigravity => self.antigravity(),
            AgentType::DeepSeek => self.deepseek(bound),
            _ => None,
        }
    }

    fn claude(&self, bound: Option<&Endpoint>) -> Option<Endpoint> {
        let cloud = CLAUDE_ROUTED_VARS
            .iter()
            .filter(|var| var.starts_with(CLAUDE_CLOUD_PREFIX))
            .any(|var| self.get(var).is_some_and(is_on));
        if cloud {
            return None;
        }
        let url = self.get("ANTHROPIC_BASE_URL").unwrap_or(CLAUDE_URL);
        let (key, as_api_key) = match (self.get("ANTHROPIC_AUTH_TOKEN"), self.get(CLAUDE_API_KEY)) {
            // The provider's own, whatever else went along.
            (Some(token), _) if bound.is_some_and(|bound| bound.key == token) => (token, false),
            _ if self.terminal.helper => return None,
            // Anthropic itself takes a bearer token only from a login.
            (Some(token), None) if !same_url(url, CLAUDE_URL) => (token, false),
            (None, Some(key)) => (key, true),
            // Without a key the login goes to the address.
            _ => return None,
        };
        Some(Endpoint {
            protocol: ProviderProtocol::AnthropicMessages,
            base_url: url.to_owned(),
            key: key.to_owned(),
            as_api_key,
        })
    }

    /// Whether the login of Claude Code goes to `url`: it has the address and
    /// no key for it.
    pub fn sends_login_to(&self, kind: AgentType, url: &str) -> bool {
        kind == AgentType::ClaudeCode
            && self.get("ANTHROPIC_BASE_URL").is_some_and(|there| same_url(there, url))
            && self.get("ANTHROPIC_AUTH_TOKEN").is_none()
            && self.get(CLAUDE_API_KEY).is_none()
    }

    /// The address and key under OpenAI's names, when both are there.
    pub fn openai(&self) -> Option<Endpoint> {
        Some(Endpoint {
            protocol: ProviderProtocol::OpenaiResponses,
            base_url: self.get("OPENAI_BASE_URL")?.to_owned(),
            key: self.get("OPENAI_API_KEY")?.to_owned(),
            as_api_key: false,
        })
    }

    fn gemini(&self, bound: Option<&Endpoint>) -> Option<Endpoint> {
        let cloud = GEMINI_CLOUD_SWITCHES
            .iter()
            .any(|var| self.get(var).is_some_and(is_on));
        if self.terminal.elsewhere || (cloud && bound.is_none()) {
            return None;
        }
        let url = self.get("GOOGLE_GEMINI_BASE_URL");
        let key = self.get("GEMINI_API_KEY");
        if url.is_none() && key.is_none() {
            return None;
        }
        Some(Endpoint {
            protocol: ProviderProtocol::Gemini,
            base_url: url.unwrap_or(GEMINI_URL).to_owned(),
            key: key.unwrap_or_default().to_owned(),
            as_api_key: false,
        })
    }

    fn antigravity(&self) -> Option<Endpoint> {
        let url = self.get("AGY_LLM_GATEWAY_URL")?;
        let protocol = match self.get(AGY_WIRE) {
            Some("openai") => ProviderProtocol::OpenaiChat,
            _ => ProviderProtocol::Gemini,
        };
        Some(Endpoint {
            protocol,
            base_url: url.to_owned(),
            key: self.get("AGY_LLM_GATEWAY_API_KEY").unwrap_or_default().to_owned(),
            as_api_key: false,
        })
    }

    fn deepseek(&self, bound: Option<&Endpoint>) -> Option<Endpoint> {
        if self.terminal.elsewhere {
            return None;
        }
        let url = self.get("DEEPSEEK_BASE_URL").unwrap_or(DEEPSEEK_URL);
        let at_bound = bound
            .filter(|bound| same_url(url, &bound.base_url) && !same_url(url, DEEPSEEK_URL));
        let key = match at_bound {
            // A key DeepSeek stored went to the provider's address too, where
            // it is none: the provider's is what was meant.
            Some(bound) => bound.key.as_str(),
            None => self.get("DEEPSEEK_API_KEY")?,
        };
        Some(Endpoint {
            protocol: ProviderProtocol::AnthropicMessages,
            base_url: url.to_owned(),
            key: key.to_owned(),
            as_api_key: false,
        })
    }

    /// What else of it a source at `endpoint` needs itself: such a source
    /// takes none of these from the agent's variables.
    pub fn extras(&self, kind: AgentType, endpoint: &Endpoint) -> Env {
        let own_place = |var: &str| {
            names(kind).is_some_and(|n| [n.url, n.key, n.model].contains(&var))
                || var == CLAUDE_API_KEY
                || CLAUDE_SLOTS.iter().any(|(_, slot)| *slot == var)
        };
        let vars: &[&str] = match kind {
            AgentType::ClaudeCode => CLAUDE_ROUTED_VARS,
            AgentType::Antigravity => &[AGY_MODELS, AGY_HEADERS],
            _ => &[],
        };
        let mut extras: Env = vars
            .iter()
            .filter(|var| goes_along(kind, var) && !own_place(var))
            .filter_map(|var| Some(((*var).to_owned(), self.get(var)?.to_owned())))
            .collect();
        // How such a source is told to send the key as an API key. To
        // Anthropic itself it always does.
        if endpoint.as_api_key && !same_url(&endpoint.base_url, CLAUDE_URL) {
            extras.insert("ANTHROPIC_AUTH_TOKEN".to_owned(), String::new());
        }
        extras
    }

    /// The model settings a source keeps for the provider it ran on, in the
    /// agent's own form. `bound`: the ones saved with the provider. `picked`:
    /// the ids Codeg added to Claude Code's model menu without one.
    pub fn model(&self, kind: AgentType, bound: Option<&str>, picked: &[String]) -> Option<String> {
        let bound = bound.map(str::trim).filter(|model| !model.is_empty());
        match kind {
            AgentType::ClaudeCode => self.claude_model(bound, picked),
            // More than a name: the agent's own list of models.
            AgentType::Codex | AgentType::Antigravity if bound.is_some() => {
                bound.map(str::to_owned)
            }
            _ => self.get(names(kind)?.model).or(bound).map(str::to_owned),
        }
    }

    fn claude_model(&self, bound: Option<&str>, picked: &[String]) -> Option<String> {
        let saved = bound
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok())
            .and_then(|value| value.as_object().cloned());
        let mut model = saved.clone().unwrap_or_default();
        for (slot, var) in CLAUDE_SLOTS {
            if let Some(value) = self.get(var) {
                model.insert((*slot).to_owned(), Value::from(value));
            }
        }
        if !picked.is_empty() && !model.contains_key(picker::PROVIDER_FIELD) {
            model.insert(picker::PROVIDER_FIELD.to_owned(), Value::from(picked.to_vec()));
        }
        if saved.as_ref() == Some(&model) {
            return bound.map(str::to_owned);
        }
        (!model.is_empty()).then(|| Value::Object(model).to_string())
    }
}

fn agy_wire(protocol: ProviderProtocol) -> &'static str {
    match protocol {
        ProviderProtocol::Gemini => "genai",
        _ => "openai",
    }
}

// ── the CLIs' files ─────────────────────────────────────────────────────────

pub(super) fn text(path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    Some(raw.trim_start_matches('\u{feff}').to_owned())
}

/// A JSON file, or null: a CLI skips one it can't read.
fn json(path: &Path) -> Value {
    text(path)
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn yaml(path: &Path) -> serde_yaml::Value {
    text(path)
        .and_then(|raw| serde_yaml::from_str(&raw).ok())
        .unwrap_or_default()
}

fn yaml_text(value: Option<&serde_yaml::Value>) -> Option<String> {
    let value = value?.as_str()?.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

/// The `env` of a CLI's settings.
fn env_of(settings: &Value) -> Env {
    let Some(env) = settings.get("env").and_then(Value::as_object) else {
        return Env::new();
    };
    env.iter()
        .filter_map(|(name, value)| {
            let value = match value {
                Value::String(value) => value.clone(),
                Value::Number(_) | Value::Bool(_) => value.to_string(),
                _ => return None,
            };
            Some((name.clone(), value))
        })
        .collect()
}

/// What v0.60.0 read from an agent's JSON settings, as it read them: all or
/// nothing.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OldConfig {
    #[serde(default, alias = "api_base_url")]
    api_base_url: Option<String>,
    #[serde(default, alias = "api_key")]
    api_key: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    env: BTreeMap<String, Value>,
}

fn taken_by_codeg(kind: AgentType, settings: Value) -> Env {
    let Ok(config) = serde_json::from_value::<OldConfig>(settings) else {
        return Env::new();
    };
    let mut out: Env = config
        .env
        .into_iter()
        .filter_map(|(name, value)| Some((name, value.as_str()?.to_owned())))
        .collect();
    if let Some(names) = names(kind) {
        // Claude Code's `model` is its own setting.
        let model = config.model.filter(|_| kind != AgentType::ClaudeCode);
        for (var, value) in [
            (names.url, config.api_base_url),
            (names.key, config.api_key),
            (names.model, model),
        ] {
            if let Some(value) = value {
                out.insert(var.to_owned(), value);
            }
        }
    }
    out.into_iter()
        .map(|(name, value)| (name, value.trim().to_owned()))
        .filter(|(_, value)| !value.is_empty())
        .collect()
}

/// The lines `NAME=value` of a `.env` file.
fn dotenv(raw: &str) -> Env {
    raw.lines()
        .filter_map(|line| {
            let line = line.trim();
            let (name, value) = line.strip_prefix("export ").unwrap_or(line).split_once('=')?;
            let name = name.trim();
            if name.is_empty() || name.starts_with('#') {
                return None;
            }
            let value = value.trim();
            let quoted = ['"', '\'']
                .iter()
                .find_map(|quote| value.strip_prefix(*quote)?.split_once(*quote))
                .map(|(inside, _)| inside);
            let value = quoted.unwrap_or_else(|| value.split('#').next().unwrap_or_default());
            Some((name.to_owned(), value.trim().to_owned()))
        })
        .collect()
}
