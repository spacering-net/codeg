//! zcode driver: `plans`. The Coding Plans of the user's own ZCode, and what each
//! of them is paid with.
//!
//! ZCode's table has a provider for every plan there is (`account:…`), of two
//! families: Z.ai's and BigModel's. Which of them the user has, nobody says in one
//! place: the app, its command line and `zcode-acp setup` each write down their
//! part, all of it under the ZCode home, and Codeg reads it there. In this order:
//!
//! - **A plan of one's own**
//!   1. a key given to `zcode-acp setup` (`acp-accounts.json`);
//!   2. a key typed into the app (`provider_config.json`);
//!   3. the app's sign-in, when that is what the family is set to
//!      (`setting.json`), or the only one the command line made. What older
//!      versions left behind of the same plan is out of date then;
//!   4. a key an older version saved (`config.json`);
//!   5. a key among the sign-ins, when none of the above files says anything: it
//!      stays there when the plan is over.
//! - **A team's plan**: the sign-in, for the team that is chosen in the app.
//! - **A Start Plan**: the token of the ZCode account, when that plan is chosen, or
//!   an older version's key.
//!
//! A key is signed with, and only one of the form `id.secret` can be.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::credentials::{fingerprint, Credentials, Entry, Store};
use super::types::{AccountConfig, AccountState};

/// Who sells a plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Family {
    Zai,
    BigModel,
}

impl Family {
    pub(super) const ALL: [Self; 2] = [Self::Zai, Self::BigModel];

    /// What ZCode calls it.
    pub(super) fn id(self) -> &'static str {
        match self {
            Self::Zai => "zai",
            Self::BigModel => "bigmodel",
        }
    }

    fn of(id: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|family| family.id() == id)
    }

    /// Where its plans' requests go.
    fn endpoint(self) -> &'static str {
        match self {
            Self::Zai => "https://api.z.ai/api/anthropic",
            Self::BigModel => "https://open.bigmodel.cn/api/anthropic",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Individual,
    Team,
    Start,
}

impl Kind {
    /// What ZCode calls it, in its table and in its settings.
    fn id(self) -> &'static str {
        match self {
            Self::Individual => "individual-coding-plan",
            Self::Team => "team-coding-plan",
            Self::Start => "start-plan",
        }
    }

    fn of(id: &str) -> Option<Self> {
        let all = [Self::Individual, Self::Team, Self::Start];
        all.into_iter().find(|kind| kind.id() == id)
    }
}

/// The team a plan is of.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(super) struct Team {
    pub organization: String,
    pub project: String,
    pub product: Option<String>,
}

/// What a plan is paid with. It holds a key, so it has no `Debug`.
#[derive(Clone, PartialEq, Eq)]
pub(super) enum Access {
    Key(String),
    /// A sign-in, which is good for a key that lasts a while
    /// ([`tokens`](super::tokens)).
    Login(Login),
}

/// A sign-in to a family.
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Login {
    pub family: Family,
    pub token: String,
    pub team: Option<Team>,
    /// The ZCode account it belongs to, by its own token.
    pub account: Option<String>,
}

impl Login {
    /// What tells this sign-in from another, for ZCode: a key it got for one isn't
    /// used for the other. The ZCode account's token says whose it is, and a new one
    /// comes with every sign-in; the family's own may change in between, and counts
    /// only without one.
    pub(super) fn scope(&self) -> String {
        let kind = match self.team {
            Some(_) => Kind::Team,
            None => Kind::Individual,
        };
        let team = self.team.as_ref().map(|team| {
            let Team {
                organization,
                project,
                product,
            } = team;
            json!([organization, project, product])
        });
        let account = match &self.account {
            Some(account) => json!(account),
            None => json!({ "token": self.token }),
        };
        let scope = json!([self.family.id(), kind.id(), team, account]);
        fingerprint(scope.to_string())
    }
}

/// Why a plan can't be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NoAccess {
    /// ZCode has nothing for it.
    None,
    /// It has, and Codeg can't open it.
    Sealed,
    /// It has a key that requests can't be signed with.
    BadKey,
}

/// ZCode's table of its own providers, as far as plans go.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Table {
    /// What a list of the user's plans has to name.
    revision: String,
    plans: Vec<Plan>,
}

#[derive(Debug, Clone, PartialEq)]
struct Plan {
    id: String,
    /// `None` for what Codeg has no key for.
    of: Option<(Family, Kind)>,
    models: Value,
}

impl Table {
    /// The table that ZCode reads from `file`, which holds `text`.
    pub(super) fn read(file: &Path, text: &str) -> Option<Self> {
        #[derive(Deserialize)]
        struct File {
            #[serde(default)]
            revision: Value,
            config: Rules,
        }
        let table: File = serde_json::from_str(text).ok()?;
        let plans = table.config.rules().filter_map(|rule| {
            let access = rule.config.access?;
            if access.kind != "zhipu-account" {
                return None;
            }
            let family = Family::of(&access.account_type);
            Some(Plan {
                id: rule.provider_id,
                of: family.zip(Kind::of(&access.mode)),
                models: rule.config.builtin_model_ids,
            })
        });
        Some(Self {
            plans: plans.collect(),
            // The hash is of the path, as the process is told it.
            revision: format!(
                "zcode-builtin:{}:{}",
                table.revision,
                fingerprint(file.to_string_lossy().as_bytes())
            ),
        })
    }

    fn plan(&self, provider: &str) -> Option<(Family, Kind)> {
        self.plans.iter().find(|plan| plan.id == provider)?.of
    }

    /// What ZCode is told of the account: that it has those plans that `has` says.
    pub(super) fn account(&self, has: impl Fn(&str) -> bool) -> AccountConfig {
        let mut providers = BTreeMap::new();
        let mut states = BTreeMap::new();
        for plan in &self.plans {
            let entitled = has(&plan.id);
            let mut provider = json!({
                "access": { "type": "zhipu-account", "entitled": entitled },
            });
            if !plan.models.is_null() {
                provider["builtinModelIds"] = plan.models.clone();
            }
            providers.insert(plan.id.clone(), provider);
            let state = AccountState {
                availability: if entitled { "available" } else { "unavailable" },
                entitled,
                current: entitled,
            };
            states.insert(plan.id.clone(), state);
        }
        AccountConfig {
            revision: format!("account:codeg:{}", uuid::Uuid::new_v4().simple()),
            based_on_z_code_builtin_revision: self.revision.clone(),
            providers,
            states,
        }
    }
}

/// `providerConfigRules`, in ZCode's table and in the user's own.
#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Rules {
    provider_config_rules: ProviderRules,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct ProviderRules {
    #[serde(deserialize_with = "super::types::readable")]
    provider_rules: Vec<Rule>,
}

impl Rules {
    fn rules(self) -> impl Iterator<Item = Rule> {
        self.provider_config_rules.provider_rules.into_iter()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Rule {
    provider_id: String,
    #[serde(default)]
    enabled: Option<bool>,
    config: RuleConfig,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RuleConfig {
    #[serde(default)]
    access: Option<RuleAccess>,
    #[serde(default)]
    api: Option<RuleApi>,
    #[serde(default)]
    builtin_model_ids: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RuleAccess {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    account_type: String,
    #[serde(default)]
    mode: String,
    #[serde(default)]
    api_key: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RuleApi {
    #[serde(default)]
    base_url: String,
}

/// The files of a ZCode home that say what the user has.
#[derive(Debug)]
pub(super) struct Home {
    folder: PathBuf,
    store: Store,
}

impl Home {
    pub(super) fn new(folder: PathBuf, store: Store) -> Self {
        Self { folder, store }
    }

    pub(super) fn store(&self) -> &Store {
        &self.store
    }

    fn file(&self, name: &str) -> Option<String> {
        std::fs::read_to_string(self.folder.join("v2").join(name)).ok()
    }

    /// What they say now. It may ask the system for a key.
    pub(super) fn look(&self) -> Holdings<'_> {
        let json = |name: &str| -> Value {
            let text = self.file(name).unwrap_or_default();
            serde_json::from_str(&text).unwrap_or_default()
        };
        let personal = self.file("provider_config.json").unwrap_or_default();
        let personal: PersonalFile = serde_json::from_str(&personal).unwrap_or_default();
        Holdings {
            given: json("acp-accounts.json"),
            personal: personal.config.rules().collect(),
            has_settings: self.folder.join("v2").join("setting.json").exists(),
            settings: json("setting.json"),
            older: json("config.json"),
            credentials: self.store.read(),
        }
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct PersonalFile {
    config: Rules,
}

/// What the files of a home say.
pub(super) struct Holdings<'a> {
    given: Value,
    personal: Vec<Rule>,
    has_settings: bool,
    settings: Value,
    older: Value,
    credentials: Credentials<'a>,
}

impl Holdings<'_> {
    /// What the plan `provider` of `table` is paid with.
    pub(super) fn access(&self, table: &Table, provider: &str) -> Result<Access, NoAccess> {
        match table.plan(provider) {
            Some((family, Kind::Individual)) => self.individual(family),
            Some((family, Kind::Team)) => self.team(family),
            Some((family, Kind::Start)) => self.start(family),
            None => Err(NoAccess::None),
        }
    }

    fn individual(&self, family: Family) -> Result<Access, NoAccess> {
        let given = &self.given["accounts"][family.id()]["apiKey"];
        let typed = self.personal.iter().filter(|rule| rule.enabled != Some(false));
        let typed = typed.filter_map(|rule| {
            let access = rule.config.access.as_ref()?;
            let api = rule.config.api.as_ref()?;
            let is_its = access.kind == "zhipu-coding-plan-api-key"
                && api.base_url.trim_end_matches('/') == family.endpoint();
            is_its.then_some(access.api_key.as_str())
        });
        let mut keys: Vec<&str> = given.as_str().into_iter().chain(typed).collect();
        // It may be set to a sign-in that is no longer there.
        let login = self.is_signed_in(family).then(|| self.login(family, None));
        let login = login.filter(|login| !matches!(login, Err(NoAccess::None)));
        if let Some(older) = self.older_key(family, "coding-plan") {
            if login.is_none() {
                keys.push(older);
            }
        }
        keys.retain(|key| !key.trim().is_empty());
        if let Some(key) = keys.iter().find(|key| can_sign(key)) {
            return Ok(Access::Key((*key).trim().to_owned()));
        }
        if let Some(login) = login {
            return login.map(Access::Login);
        }
        if !keys.is_empty() {
            return Err(NoAccess::BadKey);
        }
        self.stored(family)
    }

    /// The key of a plan of one's own that the store still has.
    fn stored(&self, family: Family) -> Result<Access, NoAccess> {
        let has_said = !self.settings["providerFamilyConnectionSelections"].is_null()
            || self.older["provider"]
                .as_object()
                .is_some_and(|all| all.keys().any(|id| id.starts_with("builtin:")));
        if has_said {
            return Err(NoAccess::None);
        }
        let start = format!(
            "account-provider:coding-plan:account:{}-{}:account:",
            family.id(),
            Kind::Individual.id()
        );
        let is_its = |name: &&str| name.starts_with(&start) && name.ends_with(":api-key");
        let Some(name) = self.credentials.names().find(is_its) else {
            return Err(NoAccess::None);
        };
        match self.credentials.get(name) {
            Entry::Open(key) if can_sign(&key) => Ok(Access::Key(key)),
            Entry::Open(_) => Err(NoAccess::BadKey),
            Entry::Sealed => Err(NoAccess::Sealed),
            Entry::Missing => Err(NoAccess::None),
        }
    }

    fn team(&self, family: Family) -> Result<Access, NoAccess> {
        let selected = self.selected(family, Kind::Team).ok_or(NoAccess::None)?;
        let named = |name: &str| {
            let text = selected.get(name)?.as_str().map(str::trim);
            text.filter(|text| !text.is_empty()).map(str::to_owned)
        };
        let (Some(organization), Some(project)) = (named("organizationId"), named("projectId"))
        else {
            return Err(NoAccess::None);
        };
        let team = Team {
            organization,
            project,
            product: named("productId"),
        };
        self.login(family, Some(team)).map(Access::Login)
    }

    fn start(&self, family: Family) -> Result<Access, NoAccess> {
        if self.selected(family, Kind::Start).is_some() {
            // One token for the account, whatever family it signed in with.
            self.login(family, None)?;
            return match self.credentials.get(ACCOUNT) {
                Entry::Open(token) => Ok(Access::Key(token)),
                Entry::Sealed => Err(NoAccess::Sealed),
                Entry::Missing => Err(NoAccess::None),
            };
        }
        let key = self.older_key(family, Kind::Start.id());
        let key = key.ok_or(NoAccess::None)?;
        Ok(Access::Key(key.to_owned()))
    }

    /// The key an older version saved for a plan that is switched on.
    fn older_key(&self, family: Family, plan: &str) -> Option<&str> {
        let provider = &self.older["provider"][format!("builtin:{}-{plan}", family.id())];
        let is_on = provider["enabled"] == Value::Bool(true);
        let key = provider["options"]["apiKey"].as_str().map(str::trim)?;
        (is_on && !key.is_empty()).then_some(key)
    }

    /// What the app is set to for `family`, when that is a plan of `kind` by its
    /// sign-in.
    fn selected(&self, family: Family, kind: Kind) -> Option<&Map<String, Value>> {
        let settings = &self.settings;
        if settings["modelProviderFamilyModes"][family.id()] == "apiKey" {
            return None;
        }
        let selected = &settings["providerFamilyConnectionSelections"][family.id()];
        let is_kind = selected["kind"] == kind.id();
        is_kind.then(|| selected.as_object())?
    }

    /// Whether a plan of one's own is used by its sign-in.
    fn is_signed_in(&self, family: Family) -> bool {
        if self.has_settings {
            return self.selected(family, Kind::Individual).is_some();
        }
        // Without the app: the command line writes down whose sign-in it made.
        let made = Family::ALL.into_iter().filter(|family| {
            let provider = format!("account:{}-{}", family.id(), Kind::Individual.id());
            let its = |what: &str| {
                let name = format!("account-provider:{provider}:{what}");
                self.credentials.text(&name)
            };
            its("auth-source").as_deref() == Some("oauth")
                && its("identity").is_some()
                && !matches!(self.token(*family), Entry::Missing)
        });
        let made: Vec<Family> = made.collect();
        made == [family]
    }

    fn login(&self, family: Family, team: Option<Team>) -> Result<Login, NoAccess> {
        let account = self.credentials.text(ACCOUNT);
        match self.token(family) {
            // The ZCode account's own token opens no team of BigModel's.
            Entry::Open(token) if team.is_some() && Some(&token) == account.as_ref() => {
                Err(NoAccess::None)
            }
            Entry::Open(token) => Ok(Login {
                family,
                token,
                team,
                account,
            }),
            Entry::Sealed => Err(NoAccess::Sealed),
            Entry::Missing => Err(NoAccess::None),
        }
    }

    /// The token of the sign-in to `family`.
    fn token(&self, family: Family) -> Entry {
        if family == Family::BigModel {
            if let Some(token) = self.linked_token() {
                return Entry::Open(token);
            }
        }
        match self.credentials.get(&format!("oauth:{}:access_token", family.id())) {
            Entry::Open(token) => {
                let bare = match token.split_once(char::is_whitespace) {
                    Some((scheme, bare)) if scheme.eq_ignore_ascii_case("bearer") => bare.trim(),
                    _ => token.as_str(),
                };
                Entry::Open(bare.to_owned())
            }
            other => other,
        }
    }

    /// The BigModel account that the ZCode account is linked to, for as long as it
    /// is the one that is signed in.
    fn linked_token(&self) -> Option<String> {
        let read = |name: &str| -> Option<Value> {
            serde_json::from_str(&self.credentials.text(name)?).ok()
        };
        let linked = read("oauth:linked_bigmodel")?;
        let provider = self.credentials.text("oauth:active_provider")?;
        let user = read(&format!("oauth:{provider}:user_info"))?;
        let mut id = &user["id"];
        if !id.is_string() && matches!(provider.as_str(), "zai" | "zai_cn") {
            id = &user["user_id"];
        }
        let token = linked["accessToken"].as_str()?.trim();
        let is_its = id.is_string() && *id == linked["userId"];
        (is_its && !token.is_empty()).then(|| token.to_owned())
    }
}

/// The token of the ZCode account, in the store.
const ACCOUNT: &str = "zcodejwttoken";

/// Whether ZCode can sign requests with `key`: one from the console, `id.secret`,
/// or one that a sign-in got.
fn can_sign(key: &str) -> bool {
    let parts: Vec<&str> = key.trim().split('.').collect();
    match parts[..] {
        [id, secret] => !id.trim().is_empty() && !secret.trim().is_empty(),
        [header, payload, signature] if !signature.is_empty() => {
            let read = |part: &str| -> Value {
                let bytes = URL_SAFE_NO_PAD.decode(part.trim_end_matches('='));
                let bytes = bytes.unwrap_or_default();
                serde_json::from_slice(&bytes).unwrap_or_default()
            };
            let (header, payload) = (read(header), read(payload));
            header["alg"] == "HS256"
                && header["typ"] == "JWT"
                && header["sign_type"] == "SIGN"
                && payload["token_use"] == "project_access"
                && payload["api_key"].as_str().is_some_and(|key| !key.is_empty())
        }
        _ => false,
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    const ZAI: &str = "account:zai-individual-coding-plan";
    const BIGMODEL: &str = "account:bigmodel-individual-coding-plan";
    const TEAM: &str = "account:bigmodel-team-coding-plan";
    const START: &str = "account:zai-start-plan";

    /// As much of ZCode's table as plans need.
    pub(in crate::drivers::zcode) fn table_text() -> String {
        let plan = |id: &str, family: &str, mode: &str| {
            json!({
                "providerId": id,
                "providerName": id,
                "config": {
                    "group": format!("{family}-family"),
                    "builtinModelIds": ["GLM-5.4", "GLM-5.3"],
                    "access": { "type": "zhipu-account", "mode": mode, "accountType": family },
                },
            })
        };
        let rules = json!([
            plan(ZAI, "zai", "individual-coding-plan"),
            plan(BIGMODEL, "bigmodel", "individual-coding-plan"),
            plan(TEAM, "bigmodel", "team-coding-plan"),
            plan(START, "zai", "start-plan"),
            plan("account:zai-highspeed-card", "zai", "highspeed"),
            { "providerId": "deepseek", "config": { "access": { "type": "api-key" } } },
        ]);
        let rules = json!({ "templateRules": [], "providerRules": rules });
        let config = json!({ "providerConfigRules": rules });
        json!({ "schemaVersion": 1, "revision": 53, "config": config }).to_string()
    }

    pub(in crate::drivers::zcode) fn table() -> Table {
        Table::read(Path::new("/launch/zcode-builtin.json"), &table_text()).unwrap()
    }

    /// A ZCode home with these files in it.
    pub(in crate::drivers::zcode) struct Fixture {
        folder: tempfile::TempDir,
    }

    impl Fixture {
        pub(in crate::drivers::zcode) fn new() -> Self {
            let folder = tempfile::tempdir().unwrap();
            std::fs::create_dir(folder.path().join("v2")).unwrap();
            Self { folder }
        }

        pub(in crate::drivers::zcode) fn has(self, name: &str, content: Value) -> Self {
            let file = self.folder.path().join("v2").join(name);
            std::fs::write(file, content.to_string()).unwrap();
            self
        }

        pub(in crate::drivers::zcode) fn home(&self) -> Home {
            let folder = self.folder.path().to_path_buf();
            let store = Store::new(&folder, Path::new("/home/me"), |_| None);
            Home::new(folder, store)
        }

        fn access(&self, provider: &str) -> Result<Access, NoAccess> {
            self.home().look().access(&table(), provider)
        }

        fn key(&self, provider: &str) -> String {
            match self.access(provider) {
                Ok(Access::Key(key)) => key,
                Ok(Access::Login(login)) => panic!("a sign-in to {:?}", login.family),
                Err(why) => panic!("{why:?}"),
            }
        }

        fn login(&self, provider: &str) -> Login {
            match self.access(provider) {
                Ok(Access::Login(login)) => login,
                Ok(Access::Key(_)) => panic!("a key"),
                Err(why) => panic!("{why:?}"),
            }
        }

        fn refused(&self, provider: &str) -> NoAccess {
            self.access(provider).err().expect("no access")
        }
    }

    fn selection(family: &str, selected: Value) -> Value {
        json!({ "providerFamilyConnectionSelections": { family: selected } })
    }

    fn individual(family: &str) -> Value {
        selection(family, json!({ "kind": "individual-coding-plan" }))
    }

    fn given(key: &str) -> Value {
        json!({ "version": 1, "accounts": { "zai": { "apiKey": key } } })
    }

    fn typed(key: &str) -> Value {
        json!({
            "config": { "providerConfigRules": { "providerRules": [
                "not a rule",
                {
                    "providerId": "zai-api",
                    "config": {
                        "access": { "type": "zhipu-coding-plan-api-key", "apiKey": key },
                        "api": { "baseUrl": "https://api.z.ai/api/anthropic/" },
                    },
                },
            ] } },
        })
    }

    fn older(key: &str) -> Value {
        json!({
            "provider": {
                "builtin:zai-coding-plan": { "enabled": true, "options": { "apiKey": key } },
                "builtin:bigmodel-coding-plan": { "enabled": false, "options": { "apiKey": key } },
            },
        })
    }

    #[test]
    fn a_plan_is_paid_with_the_first_of_its_keys() {
        let home = Fixture::new();
        assert_eq!(home.refused(ZAI), NoAccess::None);
        let home = home.has("config.json", older("old.key"));
        assert_eq!(home.key(ZAI), "old.key");
        assert_eq!(home.refused(BIGMODEL), NoAccess::None, "it is switched off");

        let signed_in = home
            .has("setting.json", individual("zai"))
            .has("credentials.json", json!({ "oauth:zai:access_token": "Bearer a-login" }));
        assert_eq!(signed_in.login(ZAI).token, "a-login", "the older key is out of date");

        let home = signed_in.has("provider_config.json", typed("typed.key"));
        assert_eq!(home.key(ZAI), "typed.key");
        let home = home.has("acp-accounts.json", given("given.key"));
        assert_eq!(home.key(ZAI), "given.key");
        // One that ZCode couldn't sign with is passed over.
        let home = home.has("acp-accounts.json", given("sk-no-dot"));
        assert_eq!(home.key(ZAI), "typed.key");
    }

    #[test]
    fn a_key_that_can_t_sign_is_said_to_be_one() {
        let home = Fixture::new().has("acp-accounts.json", given("sk-no-dot"));
        assert_eq!(home.refused(ZAI), NoAccess::BadKey);

        let part = |value: Value| URL_SAFE_NO_PAD.encode(value.to_string());
        let header = part(json!({ "alg": "HS256", "typ": "JWT", "sign_type": "SIGN" }));
        let payload = part(json!({ "token_use": "project_access", "api_key": "id" }));
        assert!(can_sign(&format!("{header}.{payload}.sig")));
        assert!(!can_sign(&format!("{payload}.{header}.sig")));
        for key in ["", ".", "id.", ".secret", "a.b.", "a.b.c.d"] {
            assert!(!can_sign(key), "{key}");
        }
    }

    #[test]
    fn a_key_left_in_the_store_counts_only_when_nothing_else_does() {
        let name = "account-provider:coding-plan:account:zai-individual-coding-plan:account:7:\
                    api-key";
        let store = json!({ name: "stored.key" });
        let home = Fixture::new().has("credentials.json", store);
        assert_eq!(home.key(ZAI), "stored.key");
        assert_eq!(home.refused(BIGMODEL), NoAccess::None);
        let home = home.has("setting.json", individual("bigmodel"));
        assert_eq!(home.refused(ZAI), NoAccess::None);

        let sealed = json!({ name: "enc:v2:os:0123:AAAA.AAAA.AAAA" });
        let home = Fixture::new().has("credentials.json", sealed);
        assert_eq!(home.refused(ZAI), NoAccess::Sealed);
    }

    #[test]
    fn a_family_that_is_set_to_keys_has_no_sign_in() {
        let mut settings = individual("zai");
        settings["modelProviderFamilyModes"] = json!({ "zai": "apiKey" });
        let home = Fixture::new()
            .has("setting.json", settings)
            .has("credentials.json", json!({ "oauth:zai:access_token": "a-login" }));
        assert_eq!(home.refused(ZAI), NoAccess::None);
    }

    #[test]
    fn the_command_line_s_sign_in_counts_when_there_is_one() {
        let made = |family: &str| {
            let provider = format!("account-provider:account:{family}-individual-coding-plan");
            json!({
                format!("{provider}:auth-source"): "oauth",
                format!("{provider}:identity"): "me",
                format!("oauth:{family}:access_token"): "a-login",
            })
        };
        let home = Fixture::new().has("credentials.json", made("bigmodel"));
        assert_eq!(home.login(BIGMODEL).token, "a-login");
        assert_eq!(home.refused(ZAI), NoAccess::None);

        let mut both = made("bigmodel");
        both.as_object_mut().unwrap().extend(made("zai").as_object().unwrap().clone());
        let home = Fixture::new().has("credentials.json", both);
        assert_eq!(home.refused(BIGMODEL), NoAccess::None, "nobody knows which");
    }

    #[test]
    fn a_linked_account_counts_while_it_is_signed_in() {
        let store = |user: &str| {
            json!({
                "oauth:active_provider": "zai_cn",
                "oauth:zai_cn:user_info": json!({ "user_id": user }).to_string(),
                "oauth:linked_bigmodel":
                    json!({ "userId": "7", "accessToken": "linked" }).to_string(),
                "oauth:bigmodel:access_token": "direct",
            })
        };
        let home = Fixture::new().has("setting.json", individual("bigmodel"));
        let home = home.has("credentials.json", store("7"));
        assert_eq!(home.login(BIGMODEL).token, "linked");
        let home = home.has("credentials.json", store("8"));
        assert_eq!(home.login(BIGMODEL).token, "direct");
    }

    #[test]
    fn a_team_s_plan_goes_by_the_team_that_is_chosen() {
        let team = json!({
            "kind": "team-coding-plan", "organizationId": "org", "projectId": "proj",
        });
        let store = json!({ "oauth:bigmodel:access_token": "a-login", ACCOUNT: "jwt" });
        let home = Fixture::new()
            .has("setting.json", selection("bigmodel", team))
            .has("credentials.json", store);
        let login = home.login(TEAM);
        assert_eq!(login.team.as_ref().map(|team| team.project.as_str()), Some("proj"));
        assert_eq!(home.refused(BIGMODEL), NoAccess::None);

        // The scope is that of ZCode's own.
        let scope = r#"["bigmodel","team-coding-plan",["org","proj",null],"jwt"]"#;
        assert_eq!(login.scope(), fingerprint(scope));

        let home = home.has(
            "credentials.json",
            json!({ "oauth:bigmodel:access_token": "jwt", ACCOUNT: "jwt" }),
        );
        assert_eq!(home.refused(TEAM), NoAccess::None);
    }

    #[test]
    fn a_sign_in_is_told_from_another_by_the_account_or_else_by_its_token() {
        let scope = |store: Value| {
            let home = Fixture::new().has("setting.json", individual("zai"));
            home.has("credentials.json", store).login(ZAI).scope()
        };
        let alone = |token: &str| scope(json!({ "oauth:zai:access_token": token }));
        assert_eq!(alone("a-login"), alone("a-login"));
        assert_ne!(alone("a-login"), alone("b-login"));
        let of = |account: &str, token: &str| {
            scope(json!({ "oauth:zai:access_token": token, ACCOUNT: account }))
        };
        assert_eq!(of("jwt", "a-login"), of("jwt", "b-login"));
        assert_ne!(of("jwt", "a-login"), of("another", "a-login"));
        assert_ne!(of("a-login", "a-login"), alone("a-login"));
    }

    #[test]
    fn a_start_plan_is_paid_with_the_account_s_token() {
        let start = selection("zai", json!({ "kind": "start-plan" }));
        let store = json!({ "oauth:zai:access_token": "a-login", ACCOUNT: "jwt" });
        let home = Fixture::new().has("credentials.json", store);
        assert_eq!(home.refused(START), NoAccess::None, "a sign-in alone is no plan");
        let home = home.has("setting.json", start);
        assert_eq!(home.key(START), "jwt");
        assert_eq!(home.refused(ZAI), NoAccess::None);
    }

    #[test]
    fn zcode_is_told_of_every_plan_whether_the_account_has_it() {
        let account = table().account(|provider| provider == ZAI);
        let hash = fingerprint("/launch/zcode-builtin.json");
        let revision = format!("zcode-builtin:53:{hash}");
        assert_eq!(account.based_on_z_code_builtin_revision, revision);
        assert_eq!(account.providers.len(), 5);
        assert!(account.states[ZAI].entitled);
        assert_eq!(account.states[START].availability, "unavailable");
        assert_eq!(
            account.providers[ZAI],
            json!({
                "access": { "type": "zhipu-account", "entitled": true },
                "builtinModelIds": ["GLM-5.4", "GLM-5.3"],
            })
        );
        assert_ne!(table().account(|_| false).revision, account.revision);
    }
}
