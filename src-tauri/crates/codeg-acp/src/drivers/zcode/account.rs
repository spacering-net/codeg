//! zcode driver: `account`. What a server's models run on.
//!
//! ZCode has two tables of providers, and is told where both are, or it doesn't
//! start: its own ([`BUILTIN_FILE_VAR`], a file of the app) and the user's
//! ([`PERSONAL_FILE_VAR`]).
//!
//! - **A model provider of Codeg's** is the only one in a table that is made for
//!   the launch, readable by the user alone. The launch says which ([`limit_env`]);
//!   the variables it says it in don't get to ZCode.
//! - **The user's own settings** are what the ZCode app saved under ZCode's home,
//!   or `zcode-acp setup` of the community's bridge; they are used in place, and
//!   never written. A Coding Plan with a key of its own is a provider whose access
//!   is `zhipu-coding-plan-api-key`. The plans ([`plans`](super::plans)) are in
//!   ZCode's own table (`account:…`): they count once ZCode was told that the
//!   account has them ([`AccountConfig`]), before a session opens, and before each
//!   request to one ZCode asks for its key ([`RuntimeHeaders`]).
//!
//! No key gets into a log, an error or a file of anybody else's.

use std::collections::BTreeMap;
use std::sync::Arc;

use codeg_protocol::agent::ResolvedLaunch;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::plans::{Access, Home, NoAccess, Table};
use super::tokens::{Console, NoToken, Tokens, WebConsole};
use super::types::{AccountConfig, RuntimeHeaders, RuntimeHeadersAsk};
use crate::acp::model_capacity;
use crate::acp::provider_binding::{models_of, OnlyProvider, ResolvedBinding, PLACEHOLDER_KEY};
use crate::models::model_provider::{ProviderModelEntry, ProviderProtocol};
#[cfg(test)]
pub(super) use crate::parsers::zcode::recorded::HOME_VAR;
pub(super) use crate::parsers::zcode::recorded::{app_home as zcode_home, HOME_BASE_VAR};

/// Where the ZCode app's table of its own providers is.
pub const BUILTIN_FILE_VAR: &str = "ZCODE_BUILTIN_PROVIDER_CONFIG_FILE";

/// Where the launch's own table is.
pub const PERSONAL_FILE_VAR: &str = "ZCODE_PERSONAL_PROVIDER_CONFIG_FILE";

/// The provider a launch is limited to, as JSON. It holds no key.
pub const SOURCE_VAR: &str = "CODEG_ZCODE_SOURCE";

/// The key of that provider.
pub const KEY_VAR: &str = "CODEG_ZCODE_KEY";

/// Limit the launch `env` is for to one provider. `default_model` is the
/// source's own, which goes before the binding's.
pub fn limit_env(
    env: &mut BTreeMap<String, String>,
    only: OnlyProvider<'_>,
    default_model: Option<&str>,
) {
    // One of ZCode's own is chosen in its settings, not by the source.
    let OnlyProvider::Model(binding) = only else {
        return;
    };
    let Ok(limit) = serde_json::to_string(&Limit::of_binding(binding, default_model)) else {
        return;
    };
    let key = match binding.api_key.as_str() {
        // ZCode has no provider without one: this way the service says that it is
        // missing.
        "" => PLACEHOLDER_KEY,
        key => key,
    };
    env.insert(SOURCE_VAR.to_owned(), limit);
    env.insert(KEY_VAR.to_owned(), key.to_owned());
}

/// The one provider a launch may use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Limit {
    /// Its id in ZCode.
    pub provider: String,
    /// What the user knows it by.
    pub name: String,
    /// ZCode's name of its format.
    pub api: String,
    pub base_url: String,
    /// The model a session starts on; the first one when there is none.
    pub model: Option<String>,
    pub models: Vec<ProviderModelEntry>,
}

impl Limit {
    /// The limit `launch` has; `None` for one on the user's own settings.
    pub fn of(launch: &ResolvedLaunch) -> Option<Self> {
        serde_json::from_str(launch.env_set.get(SOURCE_VAR)?).ok()
    }

    fn of_binding(binding: &ResolvedBinding, default_model: Option<&str>) -> Self {
        // One picked in the menu is stored as `<provider>\<model>`.
        fn plain(model: &str) -> &str {
            model.rsplit_once('\\').map_or(model, |(_, model)| model)
        }
        let binding = ResolvedBinding {
            model: binding.model.as_deref().map(plain).map(str::to_owned),
            ..binding.clone()
        };
        let (mut models, model) = models_of(&binding, default_model.map(plain));
        for model in &mut models {
            let known = || model_capacity::context_window(&model.id);
            model.context_window = model.context_window.or_else(known);
        }
        let base = binding.base_url.trim().trim_end_matches('/');
        // ZCode wants the version in every address.
        let (api, base_url) = match binding.protocol {
            ProviderProtocol::AnthropicMessages => ("anthropic-messages", format!("{base}/v1")),
            ProviderProtocol::OpenaiChat => ("openai-chat-completions", base.to_owned()),
            ProviderProtocol::OpenaiResponses => ("openai-responses", base.to_owned()),
            // It has no client for this one. Its service talks the other format, too.
            ProviderProtocol::Gemini => (
                "openai-chat-completions",
                format!("{base}/v1beta/openai"),
            ),
        };
        Self {
            provider: format!("custom:{}", binding.id),
            name: binding.name.clone(),
            api: api.to_owned(),
            base_url,
            model,
            models,
        }
    }

    /// The table of providers with this one alone, as ZCode reads it.
    pub(super) fn table(&self, key: &str) -> Value {
        let first = self.models.first().map(|model| model.id.as_str());
        let model = self.model.as_deref().or(first);
        let ids: Vec<&str> = self.models.iter().map(|model| model.id.as_str()).collect();
        let sizes = self.models.iter().filter_map(|model| {
            let size = model.context_window.filter(|size| *size > 0)?;
            Some(json!({
                "providerId": self.provider,
                "modelId": model.id,
                "config": { "properties": { "contextWindow": size } },
            }))
        });
        let mut config = json!({
            "providerConfigRules": { "providerRules": [{
                "providerId": self.provider,
                "providerName": self.name,
                "config": {
                    "group": "standard-personal",
                    "access": { "type": "api-key", "apiKey": key },
                    "api": { "type": self.api, "baseUrl": self.base_url, "headers": {} },
                    "personalModelIds": ids,
                },
            }] },
            "modelConfigRules": {
                "providerModelRules": sizes.collect::<Vec<Value>>(),
                "manualProviderModelRules": [],
            },
        });
        if let Some(model) = model {
            config["defaultModelSelection"] =
                json!({ "providerId": self.provider, "modelId": model });
        }
        json!({ "schemaVersion": 1, "config": config })
    }
}

/// The key can't be fetched right now: the message says why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Unreachable(pub String);

/// What a server's requests are paid with, as far as ZCode asks for it.
pub(super) struct Account {
    /// ZCode's own table; `None` when nobody knows where it is.
    table: Option<Table>,
    /// The user's own settings; `None` for a launch that runs on a provider of
    /// Codeg's.
    own: Option<Own>,
}

struct Own {
    home: Home,
    tokens: Tokens,
}

impl Account {
    /// That of a launch on the provider it is limited to, which has its key in its
    /// table.
    pub(super) fn limited(table: Option<Table>) -> Self {
        Self { table, own: None }
    }

    /// That of the user's own settings.
    pub(super) fn own(table: Option<Table>, home: Home) -> Self {
        Self::with(table, home, Arc::new(WebConsole))
    }

    fn with(table: Option<Table>, home: Home, console: Arc<dyn Console>) -> Self {
        let tokens = Tokens::new(console);
        Self {
            table,
            own: Some(Own { home, tokens }),
        }
    }

    /// What `ask` is asked for a plan, on a thread that may wait: the system may put
    /// a question to the user before it gives the key of ZCode's sign-ins.
    async fn blocking<T: Send + 'static>(
        self: &Arc<Self>,
        ask: impl FnOnce(&Self) -> T + Send + 'static,
    ) -> Option<T> {
        let account = Arc::clone(self);
        let asking = tokio::task::spawn_blocking(move || ask(&account));
        asking.await.ok()
    }

    fn access(&self, provider: &str) -> Result<Access, NoAccess> {
        match (&self.own, &self.table) {
            (Some(own), Some(table)) => own.home.look().access(table, provider),
            _ => Err(NoAccess::None),
        }
    }

    /// Which plans ZCode is told of as a session opens; `None` when nobody knows
    /// how. A launch that is limited to a provider has none, whatever sign-ins
    /// ZCode finds.
    pub(super) async fn config(self: &Arc<Self>) -> Option<AccountConfig> {
        let config = self.blocking(|account| {
            let table = account.table.as_ref()?;
            let Some(own) = &account.own else {
                return Some(table.account(|_| false));
            };
            own.home.store().ask_again();
            let holdings = own.home.look();
            // One that can't be used is there all the same: whoever chooses it hears
            // what to do about it.
            let has = |provider: &str| holdings.access(table, provider) != Err(NoAccess::None);
            Some(table.account(has))
        });
        config.await.flatten()
    }

    /// The key for a request to one of the plans of ZCode's own table.
    pub(super) async fn headers(
        self: &Arc<Self>,
        ask: &RuntimeHeadersAsk,
    ) -> Result<RuntimeHeaders, Unreachable> {
        let provider = ask.provider_id.clone();
        let access = self.blocking(move |account| account.access(&provider)).await;
        let access = access.unwrap_or(Err(NoAccess::None));
        let refused = |message: String| Ok(RuntimeHeaders::Refused { message });
        let access = match access {
            Ok(access) => access,
            Err(why) => return refused(why_not(why, &ask.provider_id)),
        };
        let scope = match &access {
            Access::Key(_) => None,
            Access::Login(login) => Some(login.scope()),
        };
        if ask.expected_account_scope.is_some() && ask.expected_account_scope != scope {
            // Another account would pay for what this one began.
            let message = "The account that pays for ZCode's plan has changed. Send the message \
                           again.";
            return refused(message.to_owned());
        }
        let login = match access {
            Access::Key(api_key) => {
                return Ok(RuntimeHeaders::Applied {
                    api_key,
                    account_scope: None,
                });
            }
            Access::Login(login) => login,
        };
        let Some(own) = &self.own else {
            return refused(why_not(NoAccess::None, &ask.provider_id));
        };
        let rejected = ask.rejected_project_token_fingerprint.as_deref();
        match own.tokens.get(&login, rejected).await {
            Ok(api_key) => Ok(RuntimeHeaders::Applied {
                api_key,
                account_scope: scope,
            }),
            Err(NoToken::Unreachable(message)) => Err(Unreachable(message)),
            Err(NoToken::Refused(message)) => refused(message),
        }
    }

    /// The answer to a value ZCode wants the system's keyring for
    /// ([`Ask::CredentialCipher`](super::types::Ask::CredentialCipher)). It may
    /// take as long as the user does to allow it. Codeg only opens what is there:
    /// nothing new is sealed, so ZCode saves none of it.
    pub(super) fn cipher(&self, params: &Value) -> Value {
        let is_asked = params["operation"] == "decrypt";
        let value = is_asked.then(|| params["value"].as_str()).flatten();
        let store = self.own.as_ref().map(|own| own.home.store());
        let open = store.zip(value).and_then(|(store, value)| store.open(value));
        let result = match open {
            Some(value) => json!({ "ok": true, "value": value }),
            None => json!({
                "ok": false,
                "error": {
                    "code": "CREDENTIAL_SECURE_STORAGE_UNAVAILABLE",
                    "message": "Codeg doesn't have the key of ZCode's sign-ins",
                },
            }),
        };
        json!({ "requestId": params["requestId"], "result": result })
    }
}

/// What the user is told when a plan has no key.
fn why_not(why: NoAccess, provider: &str) -> String {
    match why {
        NoAccess::None => format!(
            "ZCode has no key and no sign-in for {provider}. Sign in in the ZCode app or in \
             Codeg's settings for ZCode, or add the key of your Coding Plan to Codeg as a model \
             provider."
        ),
        NoAccess::Sealed => format!(
            "ZCode's sign-in for {provider} is locked in the keyring of the system, and Codeg \
             can't open it here. To be asked for it again, close this conversation and open it \
             again. Or add the key of your Coding Plan to Codeg as a model provider: it needs \
             no keyring."
        ),
        NoAccess::BadKey => format!(
            "The key ZCode has for {provider} isn't one it can use: that looks like \
             `<id>.<secret>`. Copy it from the console once more, and set it in the ZCode app \
             or add it to Codeg as a model provider."
        ),
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::drivers::zcode::credentials::fingerprint;
    use crate::drivers::zcode::plans::tests::{table, Fixture};
    use crate::drivers::zcode::tokens::tests::FakeConsole;

    pub(in crate::drivers::zcode) fn binding(
        protocol: ProviderProtocol,
        base_url: &str,
    ) -> ResolvedBinding {
        let entry = |id: &str, context_window: Option<u64>| ProviderModelEntry {
            id: id.to_owned(),
            name: None,
            context_window,
        };
        ResolvedBinding {
            id: "codeg-0123456789".to_owned(),
            name: "My gateway".to_owned(),
            protocol,
            base_url: base_url.to_owned(),
            api_key: "sk-secret".to_owned(),
            model: Some("custom:codeg-9876543210\\m2".to_owned()),
            models: vec![entry("m1", Some(400_000)), entry("org/m3", None)],
        }
    }

    fn limited(binding: &ResolvedBinding, default_model: Option<&str>) -> Limit {
        let mut env = BTreeMap::new();
        limit_env(&mut env, OnlyProvider::Model(binding), default_model);
        serde_json::from_str(&env[SOURCE_VAR]).unwrap()
    }

    #[test]
    fn codeg_s_provider_is_the_only_one_and_its_key_goes_alone() {
        let gateway = binding(ProviderProtocol::AnthropicMessages, "https://gw.example/ ");
        let mut env = BTreeMap::new();
        limit_env(&mut env, OnlyProvider::Model(&gateway), None);
        assert_eq!(env[KEY_VAR], "sk-secret");
        assert!(!env[SOURCE_VAR].contains("sk-secret"));

        let limit = limited(&gateway, None);
        assert_eq!(
            limit.table("sk-secret"),
            json!({
                "schemaVersion": 1,
                "config": {
                    "providerConfigRules": { "providerRules": [{
                        "providerId": "custom:codeg-0123456789",
                        "providerName": "My gateway",
                        "config": {
                            "group": "standard-personal",
                            "access": { "type": "api-key", "apiKey": "sk-secret" },
                            "api": {
                                "type": "anthropic-messages",
                                "baseUrl": "https://gw.example/v1",
                                "headers": {},
                            },
                            "personalModelIds": ["m1", "org/m3", "m2"],
                        },
                    }] },
                    "modelConfigRules": {
                        "providerModelRules": [{
                            "providerId": "custom:codeg-0123456789",
                            "modelId": "m1",
                            "config": { "properties": { "contextWindow": 400_000 } },
                        }],
                        "manualProviderModelRules": [],
                    },
                    "defaultModelSelection": {
                        "providerId": "custom:codeg-0123456789",
                        "modelId": "m2",
                    },
                },
            })
        );
    }

    #[test]
    fn the_source_s_own_default_goes_first() {
        let gateway = binding(ProviderProtocol::OpenaiChat, "https://gw/v1/");
        let limit = limited(&gateway, Some("custom:codeg-0123456789\\org/m3"));
        assert_eq!(limit.model.as_deref(), Some("org/m3"));
        assert_eq!(limit.base_url, "https://gw/v1");
        assert_eq!(limit.api, "openai-chat-completions");

        let mut empty = binding(ProviderProtocol::OpenaiResponses, "https://gw/v1");
        empty.model = None;
        empty.api_key = String::new();
        let mut env = BTreeMap::new();
        limit_env(&mut env, OnlyProvider::Model(&empty), None);
        assert_eq!(env[KEY_VAR], PLACEHOLDER_KEY);
        let table = limited(&empty, None).table("key");
        assert_eq!(table["config"]["defaultModelSelection"]["modelId"], "m1");
    }

    fn ask(provider: &str) -> RuntimeHeadersAsk {
        RuntimeHeadersAsk {
            session_id: "sess_1".to_owned(),
            provider_id: provider.to_owned(),
            expected_account_scope: None,
            rejected_project_token_fingerprint: None,
        }
    }

    const PLAN: &str = "account:zai-individual-coding-plan";

    fn signed_in() -> Fixture {
        let selected = json!({
            "providerFamilyConnectionSelections": { "zai": { "kind": "individual-coding-plan" } },
        });
        Fixture::new()
            .has("setting.json", selected)
            .has("credentials.json", json!({ "oauth:zai:access_token": "a-login" }))
    }

    #[tokio::test]
    async fn a_sign_in_s_plan_is_told_of_and_its_requests_get_a_token() {
        let fixture = signed_in();
        let console = Arc::new(FakeConsole::default());
        let account = Account::with(Some(table()), fixture.home(), console.clone());
        let account = Arc::new(account);
        let config = account.config().await.unwrap();
        assert!(config.states[PLAN].entitled);
        assert!(!config.states["account:zai-start-plan"].entitled);

        console.has_a_plan("t1");
        let headers = account.headers(&ask(PLAN)).await.unwrap();
        let RuntimeHeaders::Applied {
            api_key,
            account_scope: Some(scope),
        } = headers
        else {
            panic!("{headers:?}");
        };
        assert_eq!(api_key, "t1");
        assert!(!format!("{:?}", account.headers(&ask(PLAN)).await).contains("t1"));

        let mut again = ask(PLAN);
        again.expected_account_scope = Some(scope);
        assert!(matches!(
            account.headers(&again).await,
            Ok(RuntimeHeaders::Applied { .. })
        ));
        again.expected_account_scope = Some(fingerprint("another"));
        assert!(matches!(
            account.headers(&again).await,
            Ok(RuntimeHeaders::Refused { .. })
        ));
    }

    #[tokio::test]
    async fn what_one_account_began_no_other_one_pays_for() {
        let mut fixture = signed_in();
        let console = Arc::new(FakeConsole::default());
        console.has_a_plan("t1");
        let account = Arc::new(Account::with(Some(table()), fixture.home(), console));
        let headers = account.headers(&ask(PLAN)).await.unwrap();
        let RuntimeHeaders::Applied { account_scope, .. } = headers else {
            panic!("{headers:?}");
        };
        let mut again = ask(PLAN);
        again.expected_account_scope = account_scope;

        // Another sign-in, and a key that somebody typed.
        let login = json!({ "oauth:zai:access_token": "b-login" });
        let key = json!({ "version": 1, "accounts": { "zai": { "apiKey": "given.key" } } });
        for (file, content) in [("credentials.json", login), ("acp-accounts.json", key)] {
            fixture = fixture.has(file, content);
            let answer = account.headers(&again).await;
            let Ok(RuntimeHeaders::Refused { message }) = answer else {
                panic!("{file}: {answer:?}");
            };
            assert!(message.contains("has changed"), "{message}");
        }
        // What begins now is paid with that.
        assert_eq!(
            account.headers(&ask(PLAN)).await.unwrap(),
            RuntimeHeaders::Applied {
                api_key: "given.key".to_owned(),
                account_scope: None,
            }
        );
    }

    #[tokio::test]
    async fn a_sign_in_the_keyring_has_locked_is_there_and_says_so() {
        let sealed = json!({ "oauth:zai:access_token": "enc:v2:os:0123:AAAA.AAAA.AAAA" });
        let fixture = signed_in().has("credentials.json", sealed);
        let console = Arc::new(FakeConsole::default());
        let account = Arc::new(Account::with(Some(table()), fixture.home(), console));
        assert!(account.config().await.unwrap().states[PLAN].entitled);
        let answer = account.headers(&ask(PLAN)).await;
        let Ok(RuntimeHeaders::Refused { message }) = answer else {
            panic!("{answer:?}");
        };
        assert!(message.contains("locked in the keyring"), "{message}");
    }

    #[tokio::test]
    async fn a_plan_nobody_has_a_key_for_says_what_to_do() {
        let console = Arc::new(FakeConsole::default());
        let home = Fixture::new();
        let account = Arc::new(Account::with(Some(table()), home.home(), console));
        let Ok(RuntimeHeaders::Refused { message }) = account.headers(&ask(PLAN)).await else {
            panic!("there is none");
        };
        assert!(message.contains("Sign in in the ZCode app"), "{message}");
    }

    #[tokio::test]
    async fn a_launch_on_a_provider_has_no_plan() {
        let account = Arc::new(Account::limited(Some(table())));
        let config = account.config().await.unwrap();
        assert!(config.states.values().all(|state| !state.entitled));
        assert!(matches!(
            account.headers(&ask(PLAN)).await,
            Ok(RuntimeHeaders::Refused { .. })
        ));
        assert!(Arc::new(Account::limited(None)).config().await.is_none());
    }

    #[test]
    fn zcode_gets_what_it_can_t_open_opened_and_nothing_sealed() {
        let home = Fixture::new();
        let account = Account::with(None, home.home(), Arc::new(FakeConsole::default()));
        let asked = |operation: &str| {
            json!({ "requestId": "r1", "operation": operation, "value": "as it is" })
        };
        assert_eq!(
            account.cipher(&asked("decrypt")),
            json!({ "requestId": "r1", "result": { "ok": true, "value": "as it is" } })
        );
        let refused = account.cipher(&asked("encrypt"));
        assert_eq!(refused["result"]["ok"], false);
        assert_eq!(refused["requestId"], "r1");
        assert_eq!(
            refused["result"]["error"]["code"],
            "CREDENTIAL_SECURE_STORAGE_UNAVAILABLE"
        );
    }
}
