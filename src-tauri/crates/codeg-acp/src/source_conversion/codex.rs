//! What Codex runs on. Its own files alone decide it, `config.toml` and
//! `auth.json`: v0.60.0 wrote a provider's address and key into them and
//! passed none at a launch.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::ran_on::{same_url, text, Endpoint, Env};
use crate::acp::codex_catalog_commit::{
    auth_api_key, lock_home, txn, write_own_provider, CatalogError, OwnProvider, Target, AUTH_REL,
    CONFIG_REL,
};
use crate::acp::provider_models::parse_http_url;
use crate::agents::resolver::CODEX_BUILT_IN_PROVIDER;

const OPENAI_URL: &str = "https://api.openai.com/v1";

/// What a provider's entry of `config.toml` sends with a request.
enum Credential {
    /// The key in the entry.
    Token(String),
    /// The key in an environment variable.
    Variable(String),
    /// What `auth.json` holds.
    Stored,
    /// A command's answer.
    Command,
    Nothing,
}

/// What `auth.json` gives: with both and no `auth_mode`, Codex takes the key.
enum Stored {
    Key(String),
    Login,
    Nothing,
}

/// The provider `config.toml` names.
struct Route {
    id: String,
    name: String,
    base_url: Option<String>,
    credential: Credential,
}

pub(super) struct Files {
    pub home: PathBuf,
    /// `None`: Codex can't read it, and doesn't start.
    route: Option<Route>,
    model: Option<String>,
    stored: Stored,
    /// The key in `auth.json`, in use or not.
    key: Option<String>,
    /// `auth.json` has a ChatGPT login.
    login: bool,
}

impl Files {
    pub fn read(home: &Path) -> Self {
        let config = match text(&home.join(CONFIG_REL)) {
            Some(raw) => raw.parse::<toml::Table>().ok(),
            None => Some(toml::Table::new()),
        };
        let setting = |name: &str| filled(config.as_ref()?.get(name));
        let in_keyring = setting("cli_auth_credentials_store").as_deref() == Some("keyring");
        let auth = text(&home.join(AUTH_REL)).unwrap_or_default();
        let key = auth_api_key(&auth);
        let auth: Value = serde_json::from_str(&auth).unwrap_or_default();
        let at = |pointer: &str| {
            auth.pointer(pointer)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
        };
        let login = at("/tokens/access_token").is_some();
        let mode = at("/auth_mode").map(str::to_ascii_lowercase);
        let stored = match (mode.as_deref(), key.clone()) {
            // What is there can't be read without asking the user.
            _ if in_keyring => Stored::Login,
            (Some("apikey") | None, Some(key)) => Stored::Key(key),
            (Some("apikey"), None) => Stored::Nothing,
            _ if login => Stored::Login,
            _ => Stored::Nothing,
        };
        Self {
            home: home.to_owned(),
            route: config.as_ref().map(route),
            model: setting("model"),
            stored,
            key,
            login,
        }
    }

    /// Whether Codex sent its requests to `bound` with its key. `var` reads an
    /// environment variable as Codex had it.
    pub fn runs_on(&self, bound: &Endpoint, var: impl Fn(&str) -> Option<String>) -> bool {
        let Some(route) = &self.route else {
            return false;
        };
        let there = route.base_url.as_deref();
        if !there.is_some_and(|url| same_url(url, &bound.base_url)) {
            return false;
        }
        let vendor = route.id == CODEX_BUILT_IN_PROVIDER;
        match &route.credential {
            Credential::Token(key) => *key == bound.key,
            // Without it Codex doesn't start a turn.
            Credential::Variable(name) => var(name).is_none_or(|key| key == bound.key),
            Credential::Nothing => true,
            Credential::Command => false,
            Credential::Stored => match &self.stored {
                Stored::Key(key) => *key == bound.key,
                // A login beside a provider's key went to the provider, which
                // can't use it. One without a key may be there for just that.
                Stored::Login => !vendor && !bound.key.is_empty(),
                Stored::Nothing => !vendor,
            },
        }
    }

    /// What the files say under the names v0.60.0 saved its copies of it.
    pub fn as_variables(&self) -> Env {
        let route = self.route.as_ref();
        let token = route.and_then(|route| match &route.credential {
            Credential::Token(key) => Some(key.clone()),
            _ => None,
        });
        let all = [
            ("OPENAI_BASE_URL", route.and_then(|route| route.base_url.clone())),
            ("OPENAI_API_KEY", token.or_else(|| self.key.clone())),
            ("OPENAI_MODEL", self.model.clone()),
        ];
        all.into_iter()
            .filter_map(|(name, value)| Some((name.to_owned(), value?)))
            .collect()
    }

    /// The environment variable Codex takes the key from.
    pub fn key_variable(&self) -> Option<&str> {
        match &self.route.as_ref()?.credential {
            Credential::Variable(name) => Some(name),
            _ => None,
        }
    }

    /// The provider whose key lies in `auth.json` beside a login, as it goes
    /// into `config.toml`: each is in the other's way there. `providers`: the
    /// ones Codex has in Codeg, whose key that is even where the login was
    /// used.
    pub fn key_to_move(&self, providers: &[Endpoint]) -> Option<OwnProvider> {
        let route = self.route.as_ref()?;
        let key = self.key.as_ref().filter(|_| self.login)?;
        let base_url = route.base_url.as_ref()?;
        let moves = match &route.credential {
            // The other half of a move that was cut short.
            Credential::Token(token) => token == key,
            Credential::Stored => {
                matches!(self.stored, Stored::Key(_))
                    || providers.iter().any(|provider| {
                        same_url(base_url, &provider.base_url) && *key == provider.key
                    })
            }
            _ => false,
        };
        let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
        let takes_one = route.id != CODEX_BUILT_IN_PROVIDER
            && route.id.bytes().all(plain)
            && parse_http_url(base_url).is_ok();
        (moves && takes_one).then(|| OwnProvider {
            // Codex keeps the id with each conversation.
            id: route.id.clone(),
            name: route.name.clone(),
            base_url: base_url.clone(),
            key: key.clone(),
        })
    }
}

fn filled(value: Option<&toml::Value>) -> Option<String> {
    let value = value?.as_str()?.trim();
    (!value.is_empty()).then(|| value.to_owned())
}

fn route(config: &toml::Table) -> Route {
    let id = filled(config.get("model_provider"))
        .unwrap_or_else(|| CODEX_BUILT_IN_PROVIDER.to_owned());
    if id == CODEX_BUILT_IN_PROVIDER {
        let base_url = filled(config.get("openai_base_url"));
        return Route {
            name: id.clone(),
            id,
            base_url: Some(base_url.unwrap_or_else(|| OPENAI_URL.to_owned())),
            credential: Credential::Stored,
        };
    }
    let entry = config
        .get("model_providers")
        .and_then(|providers| providers.get(&id))
        .and_then(toml::Value::as_table);
    let get = |name: &str| entry.and_then(|entry| entry.get(name));
    // The order Codex looks in.
    let credential = if let Some(name) = filled(get("env_key")) {
        Credential::Variable(name)
    } else if let Some(token) = filled(get("experimental_bearer_token")) {
        Credential::Token(token)
    } else if get("auth").is_some() {
        Credential::Command
    } else if get("requires_openai_auth").and_then(toml::Value::as_bool) == Some(true) {
        Credential::Stored
    } else {
        Credential::Nothing
    };
    Route {
        name: filled(get("name")).unwrap_or_else(|| id.clone()),
        id,
        base_url: filled(get("base_url")),
        credential,
    }
}

/// Moves the key [`Files::key_to_move`] found. Done twice it changes nothing
/// more, and cut short between the files Codex uses the same key as before.
pub(super) async fn move_key(home: &Path, provider: OwnProvider) -> Result<(), CatalogError> {
    let key = provider.key.clone();
    write_own_provider(home, provider).await?;
    let locked = lock_home(home).await?;
    if let Some(auth) = without_key(locked.published().auth_text(), &key) {
        let target = Target::write(AUTH_REL, auth.into_bytes());
        txn::commit_files(locked.guard(), vec![target])?;
    }
    Ok(())
}

/// `auth.json` with its login alone; `None` when `key` isn't in it.
fn without_key(auth: &str, key: &str) -> Option<String> {
    if auth_api_key(auth).as_deref() != Some(key) {
        return None;
    }
    let mut auth: Value = serde_json::from_str(auth).ok()?;
    let fields = auth.as_object_mut()?;
    fields.remove("OPENAI_API_KEY");
    let by_key = fields
        .get("auth_mode")
        .and_then(Value::as_str)
        .is_some_and(|mode| mode.trim().eq_ignore_ascii_case("apikey"));
    if by_key {
        fields.remove("auth_mode");
    }
    serde_json::to_string_pretty(&auth).ok()
}
