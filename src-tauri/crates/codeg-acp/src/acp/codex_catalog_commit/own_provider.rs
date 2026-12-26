//! What Codex runs on in a terminal, written into the config.toml of a
//! `CODEX_HOME`: root `model_provider` and that provider's entry, with the key
//! in the entry (`experimental_bearer_token`). auth.json is never touched: it
//! holds the ChatGPT login, which works again as soon as `model_provider` goes
//! ([`with_login`]).

use std::path::Path;

use super::{
    doc_root_str, err, is_codeg_catalog_ref, lock_home, parse_doc, remove_root, set_root, txn,
    CatalogError, CommitOutcome, Target, CONFIG_REL,
};
use crate::acp::codex_catalog_refresh::{self as refresh, Kick};
use crate::acp::provider_models::parse_http_url;
use crate::agents::resolver::codex_provider_name;

/// Ids codex keeps for providers of its own. An entry does not configure one
/// of them: codex ignores it, or refuses the whole file for its fields.
const BUILT_IN_PROVIDERS: &[&str] = &[
    "openai",
    "amazon-bedrock",
    "amazon-bedrock-runtime",
    "gcp",
    "ollama",
    "lmstudio",
];

/// Where an entry can say who signs its requests. codex reads `env_key` before
/// the token and refuses `auth` next to it; `requires_openai_auth` would ask
/// for a ChatGPT login first.
const OTHER_KEYS: &[&str] = &[
    "env_key",
    "env_key_instructions",
    "auth",
    "requires_openai_auth",
];

/// A model provider that speaks OpenAI Responses.
#[derive(Clone, PartialEq, Eq)]
pub struct OwnProvider {
    /// Its id in config.toml: letters, digits, `_` and `-`. codex keeps the id
    /// with each thread, so writing under the same one keeps them resumable.
    pub id: String,
    /// What codex calls it; the id when blank.
    pub name: String,
    pub base_url: String,
    /// Empty for a provider that takes none.
    pub key: String,
}

impl std::fmt::Debug for OwnProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OwnProvider")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

impl OwnProvider {
    fn check(&self) -> Result<(), CatalogError> {
        let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'_' || b == b'-';
        if self.id.is_empty() || !self.id.bytes().all(plain) {
            return Err(err(
                "invalid_config",
                format!("not a provider id for config.toml: {:?}", self.id),
            ));
        }
        if BUILT_IN_PROVIDERS.contains(&self.id.as_str()) {
            return Err(err(
                "invalid_config",
                format!("`{}` is a provider codex keeps itself", self.id),
            ));
        }
        parse_http_url(&self.base_url).map(|_| ())
    }

    /// The name codex gets: it refuses an entry without one.
    fn shown_name(&self) -> &str {
        codex_provider_name(&self.id, &self.name)
    }
}

/// Make `provider` the one Codex runs on in `home`. An entry that is there
/// under its id for the same address keeps what else it holds (headers, query
/// parameters); one for another address is replaced. The caller backs up the
/// file first where the user should be able to go back.
#[codeg_macros::boxed_async]
pub async fn write_own_provider(
    home: &Path,
    provider: OwnProvider,
) -> Result<CommitOutcome, CatalogError> {
    write_own_config(home, |config| with_provider(config, &provider)).await
}

/// Write what `edit` makes of the text of `home`'s config.toml, under its
/// lock.
pub(crate) async fn write_own_config(
    home: &Path,
    edit: impl FnOnce(&str) -> Result<String, CatalogError> + Send,
) -> Result<CommitOutcome, CatalogError> {
    let locked = lock_home(home).await?;
    let published = locked.published();
    let config_toml = edit(published.config_text())?;
    let target = Target::write(CONFIG_REL, config_toml.clone().into_bytes());
    let report = txn::commit_files(locked.guard(), vec![target])?;
    let outcome = CommitOutcome {
        changed: report.changed,
        config_toml,
        auth_json: published.auth_text().to_string(),
        meta: published.meta.clone(),
    };
    drop(locked);
    // A list published here came from the provider before this one.
    refresh::kick(Kick::Published);
    Ok(outcome)
}

/// `config` with `provider` as the one Codex runs on.
pub(crate) fn with_provider(config: &str, provider: &OwnProvider) -> Result<String, CatalogError> {
    provider.check()?;
    let not_a_table = |what: String| err("invalid_config", format!("{what} is not a table"));
    let id = provider.id.as_str();
    let base_url = provider.base_url.trim();
    let mut doc = parse_doc(config)?;
    if doc.get("model_provider").and_then(toml_edit::Item::as_str) != Some(id) {
        set_root(&mut doc, "model_provider", Some(id));
    }
    let providers = &mut doc["model_providers"];
    if providers.is_none() {
        let mut table = toml_edit::Table::new();
        table.set_implicit(true);
        *providers = toml_edit::Item::Table(table);
    }
    let providers = providers
        .as_table_like_mut()
        .ok_or_else(|| not_a_table("model_providers".into()))?;
    let same_address = providers
        .get(id)
        .and_then(|entry| entry.as_table_like())
        .and_then(|entry| entry.get("base_url")?.as_str())
        .is_some_and(|there| {
            there.trim().trim_end_matches('/') == base_url.trim_end_matches('/')
        });
    if !same_address {
        providers.insert(id, toml_edit::Item::Table(toml_edit::Table::new()));
    }
    let entry = providers
        .get_mut(id)
        .and_then(|entry| entry.as_table_like_mut())
        .ok_or_else(|| not_a_table(format!("model_providers.{id}")))?;
    for key in OTHER_KEYS {
        entry.remove(key);
    }
    set(entry, "name", provider.shown_name());
    set(entry, "base_url", base_url);
    set(entry, "wire_api", "responses");
    match provider.key.trim() {
        "" => {
            entry.remove("experimental_bearer_token");
        }
        key => set(entry, "experimental_bearer_token", key),
    }
    Ok(doc.to_string())
}

/// `config` with `model` as the one a session starts on.
pub(crate) fn with_model(config: &str, model: &str) -> Result<String, CatalogError> {
    let mut doc = parse_doc(config)?;
    if doc_root_str(&doc, "model").as_deref() != Some(model) {
        set_root(&mut doc, "model", Some(model));
    }
    Ok(doc.to_string())
}

/// `config` on the ChatGPT login of auth.json: what chooses a provider or
/// sends the login somewhere else goes, and so does a model OpenAI doesn't
/// have. The providers' entries stay: codex keeps their ids with the threads.
pub(crate) fn with_login(config: &str) -> Result<String, CatalogError> {
    let mut doc = parse_doc(config)?;
    let by_key = doc_root_str(&doc, "forced_login_method").as_deref() == Some("api");
    let foreign = doc_root_str(&doc, "model").is_some_and(|model| !is_openais(&model));
    for (name, goes) in [
        ("model_provider", true),
        ("openai_base_url", true),
        ("chatgpt_base_url", true),
        ("forced_login_method", by_key),
        ("model", foreign),
    ] {
        if goes {
            remove_root(&mut doc, name);
        }
    }
    Ok(doc.to_string())
}

/// `config` of `home` without the model list codeg published there: it is of
/// the provider before, and would go on choosing the `model`.
pub(crate) fn without_list(config: &str, home: &Path) -> Result<String, CatalogError> {
    let mut doc = parse_doc(config)?;
    let list = doc_root_str(&doc, "model_catalog_json");
    if list.is_some_and(|list| is_codeg_catalog_ref(&list, home)) {
        remove_root(&mut doc, "model_catalog_json");
    }
    Ok(doc.to_string())
}

/// Whether `model` is a name OpenAI gives its own.
fn is_openais(model: &str) -> bool {
    ["gpt-", "codex-"].iter().any(|start| model.starts_with(start))
}

/// Set `name`, unless it is `value` already: writing it anew would drop the
/// comment beside it.
fn set(entry: &mut dyn toml_edit::TableLike, name: &str, value: &str) {
    if entry.get(name).and_then(toml_edit::Item::as_str) != Some(value) {
        entry.insert(name, toml_edit::value(value));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::codex_catalog_commit::tests::{Env, AUTH};
    use crate::acp::codex_catalog_commit::{ask_of, Ask, AUTH_REL};

    const LOGIN: &str = r#"{"auth_mode":"chatgpt","tokens":{"access_token":"at"}}"#;

    fn provider(id: &str, name: &str, base_url: &str, key: &str) -> OwnProvider {
        OwnProvider {
            id: id.into(),
            name: name.into(),
            base_url: base_url.into(),
            key: key.into(),
        }
    }

    fn entry(config: &str, id: &str) -> toml::Table {
        let value: toml::Table = config.parse().unwrap();
        assert_eq!(value["model_provider"].as_str(), Some(id), "{config}");
        value["model_providers"][id].as_table().unwrap().clone()
    }

    /// The key goes into the entry, never into auth.json, and everything else
    /// in both files stays.
    #[tokio::test]
    async fn a_provider_is_written_into_config_toml_alone() {
        let env = Env::new();
        env.write(
            CONFIG_REL,
            "# mine\nmodel = \"gpt-6.1\"\n\n[model_providers.other]\nname = \"o\"\n",
        );
        env.write(AUTH_REL, LOGIN);
        let relay = provider("codeg", "My relay", " https://r.example/v1 ", " sk-relay ");
        let done = write_own_provider(&env.home(), relay.clone()).await.unwrap();
        assert_eq!(done.changed, [CONFIG_REL]);
        assert_eq!(env.read(AUTH_REL).as_deref(), Some(LOGIN));
        let config = env.read(CONFIG_REL).unwrap();
        assert_eq!(config, done.config_toml);
        assert!(config.contains("# mine") && config.contains("model = \"gpt-6.1\""));
        assert!(config.contains("[model_providers.other]"));
        let entry = entry(&config, "codeg");
        assert_eq!(entry["name"].as_str(), Some("My relay"));
        assert_eq!(entry["base_url"].as_str(), Some("https://r.example/v1"));
        assert_eq!(entry["wire_api"].as_str(), Some("responses"));
        assert_eq!(entry["experimental_bearer_token"].as_str(), Some("sk-relay"));
        assert_eq!(entry.len(), 4);
        // The same again changes nothing.
        let again = write_own_provider(&env.home(), relay).await.unwrap();
        assert!(again.changed.is_empty());
    }

    /// An entry for the same address keeps the user's headers and loses what
    /// would sign in place of the token; one for another address is not mixed
    /// with the new one.
    #[tokio::test]
    async fn an_entry_of_the_same_address_keeps_the_rest_of_it() {
        let env = Env::new();
        env.write(
            CONFIG_REL,
            "model_provider = \"codeg\"\n\n[model_providers.codeg]\nname = \"codeg\"\n\
             base_url = \"https://r.example/v1/\"\nrequires_openai_auth = true\n\
             env_key = \"RELAY_KEY\"\n\n[model_providers.codeg.http_headers]\nX-Org = \"o\"\n",
        );
        let same = provider("codeg", "codeg", "https://r.example/v1", "sk-1");
        let done = write_own_provider(&env.home(), same).await.unwrap();
        let kept = entry(&done.config_toml, "codeg");
        assert_eq!(kept["http_headers"]["X-Org"].as_str(), Some("o"));
        assert!(!kept.contains_key("requires_openai_auth") && !kept.contains_key("env_key"));

        let moved = provider("codeg", "codeg", "https://other.example/v1", "sk-2");
        let done = write_own_provider(&env.home(), moved).await.unwrap();
        let replaced = entry(&done.config_toml, "codeg");
        assert!(!replaced.contains_key("http_headers"), "{}", done.config_toml);
        assert_eq!(replaced["experimental_bearer_token"].as_str(), Some("sk-2"));

        // One that takes no key: the old one goes.
        let keyless = provider("codeg", "codeg", "https://other.example/v1", "");
        let done = write_own_provider(&env.home(), keyless).await.unwrap();
        assert!(!entry(&done.config_toml, "codeg").contains_key("experimental_bearer_token"));
    }

    #[tokio::test]
    async fn comments_beside_what_stays_stay() {
        let env = Env::new();
        let config = "model_provider = \"codeg\" # the relay\n\n[model_providers.codeg]\n\
                      name = \"Relay\" # ours\nbase_url = \"https://r.example/v1\" # eu\n\
                      wire_api = \"responses\" # not chat\n\
                      experimental_bearer_token = \"sk-1\" # until May\n";
        env.write(CONFIG_REL, config);
        let same = provider("codeg", "Relay", "https://r.example/v1", "sk-1");
        let done = write_own_provider(&env.home(), same).await.unwrap();
        assert!(done.changed.is_empty());

        let new_key = provider("codeg", "Relay", "https://r.example/v1", "sk-2");
        let done = write_own_provider(&env.home(), new_key).await.unwrap();
        for comment in ["# the relay", "# ours", "# eu", "# not chat"] {
            assert!(done.config_toml.contains(comment), "{}", done.config_toml);
        }
        let entry = entry(&done.config_toml, "codeg");
        assert_eq!(entry["experimental_bearer_token"].as_str(), Some("sk-2"));
    }

    #[tokio::test]
    async fn an_id_codex_refuses_and_a_missing_address_write_nothing() {
        let env = Env::new();
        for id in ["", "openai", "gcp", "amazon-bedrock", "a.b", "with space"] {
            let refused = provider(id, "n", "https://r.example/v1", "sk");
            let e = write_own_provider(&env.home(), refused).await.unwrap_err();
            assert_eq!(e.code, "invalid_config", "{id}");
        }
        let nowhere = provider("codeg", "n", " ", "sk");
        assert!(write_own_provider(&env.home(), nowhere).await.is_err());
        assert!(env.read(CONFIG_REL).is_none());
    }

    /// Back on the login: only what chose something else goes.
    #[test]
    fn the_login_is_used_once_nothing_goes_before_it() {
        let config = "# mine\nmodel_provider = \"codeg\"\nmodel = \"deepseek-v4\"\n\
                      openai_base_url = \"https://o.example/v1\"\n\
                      chatgpt_base_url = \"https://c.example\"\nforced_login_method = \"api\"\n\
                      model_reasoning_effort = \"high\"\n\n[model_providers.codeg]\n\
                      name = \"codeg\"\nbase_url = \"https://r.example/v1\"\n";
        let text = with_login(config).unwrap();
        assert_eq!(
            text.parse::<toml::Table>().unwrap(),
            "model_reasoning_effort = \"high\"\n[model_providers.codeg]\nname = \"codeg\"\n\
             base_url = \"https://r.example/v1\"\n"
                .parse::<toml::Table>()
                .unwrap()
        );
        assert!(text.contains("# mine"), "{text}");

        // What the login can be used with stays as it is.
        let fits = "model = \"gpt-6.1\" # fast\nforced_login_method = \"chatgpt\"\n";
        assert_eq!(with_login(fits).unwrap(), fits);
        assert_eq!(with_login("model = ").unwrap_err().code, "invalid_config");
    }

    #[test]
    fn only_a_list_of_codegs_goes_with_its_provider() {
        let env = Env::new();
        let named = |list: &str| format!("model_catalog_json = \"{list}\"\nmodel = \"glm-5.2\"\n");
        let codegs = named(crate::acp::codex_model_catalog::CATALOG_REL);
        assert_eq!(without_list(&codegs, &env.home()).unwrap(), "model = \"glm-5.2\"\n");
        let theirs = named("mine.json");
        assert_eq!(without_list(&theirs, &env.home()).unwrap(), theirs);
    }

    #[test]
    fn a_model_is_set_beside_the_rest() {
        let config = "model = \"gpt-6.1\"\nsandbox_mode = \"read-only\"\n";
        let text = with_model(config, "glm-5.2").unwrap();
        assert_eq!(text, "model = \"glm-5.2\"\nsandbox_mode = \"read-only\"\n");
        assert_eq!(with_model(&text, "glm-5.2").unwrap(), text);
    }

    /// codex refuses an entry without a name, and takes some names for the
    /// vendor's own.
    #[test]
    fn the_name_is_never_blank_or_a_vendors() {
        for (name, shown) in [
            ("My relay", "My relay"),
            ("  ", "codeg"),
            ("OpenAI", "codeg"),
            ("amazon bedrock", "codeg"),
        ] {
            let provider = provider("codeg", name, "https://r.example/v1", "sk");
            assert_eq!(provider.shown_name(), shown, "{name:?}");
        }
    }

    #[test]
    fn the_key_is_not_in_the_debug_form() {
        let provider = provider("codeg", "n", "https://r.example/v1", "sk-secret");
        assert!(!format!("{provider:?}").contains("sk-secret"));
    }

    /// The list of a provider written this way is asked for with its token,
    /// whatever key auth.json holds.
    #[tokio::test]
    async fn the_list_is_asked_for_with_the_entrys_token() {
        let env = Env::new();
        let intent = Some(r#"{"customs":[],"catalog":{"format":"native"}}"#);
        let relay = provider("codeg", "codeg", "https://r.example/v1", "sk-token");
        let done = write_own_provider(&env.home(), relay).await.unwrap();
        let asked = ask_of(intent, &done.config_toml, AUTH).unwrap();
        let same_key = ask_of(intent, &done.config_toml, r#"{"OPENAI_API_KEY":"sk-x"}"#).unwrap();
        let digest = |ask: &Ask| ask.request.as_ref().unwrap().key_digest();
        assert_eq!(digest(&asked), digest(&same_key));
        assert!(ask_of(intent, &done.config_toml, "").is_ok());
    }
}
