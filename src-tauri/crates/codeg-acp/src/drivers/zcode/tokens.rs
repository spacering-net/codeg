//! zcode driver: `tokens`. The keys a sign-in is good for.
//!
//! Since its 3.15 the app keeps no key of a Coding Plan. It trades its sign-in for
//! one that lasts a while, with the console of whoever sells the plan, and so does
//! Codeg:
//!
//! 1. which organizations and projects the account has. A plan of one's own is in
//!    the project the console makes for everybody, a team's in the one that is
//!    chosen;
//! 2. the key the app made for itself there. Codeg makes none: when it is missing,
//!    the app has to be opened once;
//! 3. a token of that key.
//!
//! A token is used until shortly before it runs out, by all the conversations on a
//! server, and is never written down. One the provider refused is not used again.
//! When the console can't be reached, one that still holds goes on.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::time::Instant;

use super::credentials::fingerprint;
use super::plans::{Family, Login, Team};
use crate::usage_limits::http;

/// How long the console has for an answer.
const ANSWER_LIMIT: Duration = Duration::from_secs(15);

/// How long before it runs out a token is replaced, so that none does on its way.
const AHEAD: Duration = Duration::from_secs(120);

/// How long one is used at most, whatever the console says.
const LONGEST: Duration = Duration::from_secs(24 * 60 * 60);

/// How long an old token goes on when the console couldn't be reached for a new
/// one.
const RETRY_AFTER: Duration = Duration::from_secs(5);

/// The names of the keys the app makes, and the kind of a team's.
const KEY_NAME: &str = "zcode-api-key";
const TEAM_KEY_NAME: &str = "zcode-team-api-key";
const TEAM_KEY_TYPE: u64 = 2;

/// What the console calls the organization and the project it makes for everybody.
const OWN_ORGANIZATION: &str = "默认机构";
const OWN_PROJECT: &str = "默认项目";

/// The kind of a project that is a team's.
const TEAM_PROJECT: &str = "2";

/// Why there is no token.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum NoToken {
    /// The console didn't answer, or not now: it may the next time.
    Unreachable(String),
    /// It said no.
    Refused(String),
}

/// How the console is asked: `POST` when there is a body.
#[async_trait]
pub(super) trait Console: Send + Sync {
    /// The status and the body of the answer.
    async fn ask(
        &self,
        url: &str,
        headers: &[(&str, String)],
        body: Option<String>,
    ) -> Result<(u16, String), String>;
}

/// The console over the network.
pub(super) struct WebConsole;

const HOSTS: &[&str] = &["api.z.ai", "bigmodel.cn"];

fn origin(family: Family) -> &'static str {
    match family {
        Family::Zai => "https://api.z.ai",
        Family::BigModel => "https://bigmodel.cn",
    }
}

#[async_trait]
impl Console for WebConsole {
    async fn ask(
        &self,
        url: &str,
        headers: &[(&str, String)],
        body: Option<String>,
    ) -> Result<(u16, String), String> {
        let method = match body {
            Some(_) => reqwest::Method::POST,
            None => reqwest::Method::GET,
        };
        // The error has the address in it at most: the token goes in a header.
        let answer = http::send(method, url, HOSTS, headers, body, "", ANSWER_LIMIT).await;
        match answer {
            Ok(answer) => Ok((answer.status, answer.body)),
            Err(crate::usage_limits::model::UsageProblem::Failed { message }) => Err(message),
            Err(_) => Err("the request failed".to_owned()),
        }
    }
}

/// One token at a time is got for a plan: whoever else needs it waits for that one.
type Plans = HashMap<(Family, Option<Team>), Arc<tokio::sync::Mutex<Held>>>;

/// The tokens a server got so far.
pub(super) struct Tokens {
    console: Arc<dyn Console>,
    plans: Mutex<Plans>,
}

#[derive(Default)]
struct Held {
    /// The sign-in all of this is of.
    login: String,
    /// Where the app's key is.
    place: Option<Place>,
    token: Option<Token>,
}

/// It is sent to nobody but the model's provider, so it has no `Debug`.
struct Token {
    text: String,
    /// When it is to be replaced, and when it is no good any more.
    replaced: Instant,
    over: Instant,
}

#[derive(Clone)]
struct Place {
    organization: String,
    project: String,
    /// The key's id.
    key: String,
}

impl Tokens {
    pub(super) fn new(console: Arc<dyn Console>) -> Self {
        Self {
            console,
            plans: Mutex::default(),
        }
    }

    /// A token for the plan `login` is to. Not the one whose fingerprint is
    /// `refused`.
    pub(super) async fn get(
        &self,
        login: &Login,
        refused: Option<&str>,
    ) -> Result<String, NoToken> {
        let plan = (login.family, login.team.clone());
        let held = {
            let mut plans = self.plans.lock().unwrap_or_else(PoisonError::into_inner);
            Arc::clone(plans.entry(plan).or_default())
        };
        let mut held = held.lock().await;
        let print = fingerprint(&login.token);
        if held.login != print {
            // Another sign-in, maybe to another account.
            *held = Held {
                login: print,
                ..Held::default()
            };
        }
        let is_refused = |token: &mut Token| refused == Some(fingerprint(&token.text).as_str());
        held.token.take_if(is_refused);
        if let Some(token) = &held.token {
            if Instant::now() < token.replaced {
                return Ok(token.text.clone());
            }
        }
        match self.fetch(login, &mut held.place).await {
            Ok(token) => {
                let text = token.text.clone();
                held.token = Some(token);
                Ok(text)
            }
            Err(error) => {
                let now = Instant::now();
                let goes_on = matches!(error, NoToken::Unreachable(_));
                match &mut held.token {
                    Some(token) if goes_on && now < token.over => {
                        token.replaced = now + RETRY_AFTER;
                        Ok(token.text.clone())
                    }
                    old => {
                        *old = None;
                        Err(error)
                    }
                }
            }
        }
    }

    async fn fetch(&self, login: &Login, place: &mut Option<Place>) -> Result<Token, NoToken> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Issued {
            #[serde(default)]
            enable: Option<bool>,
            access_token: String,
            expires_in: f64,
        }
        let found = match place.take() {
            Some(place) => place,
            None => self.find(login).await?,
        };
        // How long it holds counts from here: the way back is no extra time, and the
        // console's clock may be another.
        let asked = Instant::now();
        let url = format!("{}/{}/access_tokens", keys_url(login, &found), encode(&found.key));
        let body = json!({ "clientType": "zcode", "clientVersion": "0.0.0" });
        let headers = [("Authorization", format!("Bearer {}", login.token))];
        let issued: Issued = self.ask(&url, &headers, Some(body.to_string())).await?;
        let holds = Duration::try_from_secs_f64(issued.expires_in).unwrap_or_default();
        let holds = holds.min(LONGEST);
        if issued.enable == Some(false) || issued.access_token.is_empty() || holds.is_zero() {
            let message = "The key of your Coding Plan is switched off. Check it in the ZCode app.";
            return Err(NoToken::Refused(message.to_owned()));
        }
        *place = Some(found);
        Ok(Token {
            text: issued.access_token,
            replaced: asked + holds.saturating_sub(AHEAD),
            over: asked + holds,
        })
    }

    /// Where the app's key for the plan is.
    async fn find(&self, login: &Login) -> Result<Place, NoToken> {
        #[derive(Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Key {
            #[serde(default)]
            name: String,
            #[serde(default)]
            key_type: Value,
            #[serde(default)]
            api_key: String,
        }
        let url = format!("{}/api/biz/customer/getCustomerInfo", origin(login.family));
        let bare = [("Authorization", login.token.clone())];
        let customer: Customer = self.ask(&url, &bare, None).await?;
        let (organization, project) = customer.project(login.team.as_ref()).ok_or_else(|| {
            let message = "The project of your Coding Plan isn't in the account ZCode is signed in \
                           to. Open the ZCode app and choose the plan again.";
            NoToken::Refused(message.to_owned())
        })?;
        let mut place = Place {
            organization,
            project,
            key: String::new(),
        };
        let mut headers = vec![match (&login.team, login.family) {
            (None, Family::Zai) => ("Authorization", format!("Bearer {}", login.token)),
            _ => ("Authorization", login.token.clone()),
        }];
        if login.team.is_some() {
            headers.push(("bigmodel-organization", place.organization.clone()));
            headers.push(("bigmodel-project", place.project.clone()));
        }
        let keys: Vec<Value> = self.ask(&keys_url(login, &place), &headers, None).await?;
        let keys = keys.into_iter().filter_map(|key| serde_json::from_value::<Key>(key).ok());
        let mut its = keys.filter(|key| match login.team {
            Some(_) => key.name == TEAM_KEY_NAME && key.key_type == TEAM_KEY_TYPE,
            None => key.name == KEY_NAME,
        });
        let key = its.find(|key| !key.api_key.is_empty()).ok_or_else(|| {
            let message = "Your Coding Plan has no key for ZCode yet. Open the ZCode app once and \
                           send a message there: it makes one.";
            NoToken::Refused(message.to_owned())
        })?;
        place.key = key.api_key;
        Ok(place)
    }

    /// The `data` of what the console answers.
    async fn ask<T: DeserializeOwned>(
        &self,
        url: &str,
        headers: &[(&str, String)],
        body: Option<String>,
    ) -> Result<T, NoToken> {
        #[derive(Deserialize)]
        struct Answer {
            code: Value,
            #[serde(default)]
            data: Value,
        }
        let mut all = vec![("Content-Type", "application/json".to_owned())];
        all.extend(headers.iter().cloned());
        let (status, text) = self.console.ask(url, &all, body).await.map_err(|error| {
            NoToken::Unreachable(format!("Your Coding Plan's key can't be fetched: {error}"))
        })?;
        let signed_out = "ZCode's sign-in to your Coding Plan has run out. Sign in again in ZCode.";
        match status {
            200..=299 => {}
            401 | 403 => return Err(NoToken::Refused(signed_out.to_owned())),
            429 | 500..=599 => {
                let message = format!("Your Coding Plan's key can't be fetched: HTTP {status}");
                return Err(NoToken::Unreachable(message));
            }
            _ => {
                let message = format!("Your Coding Plan's key was refused: HTTP {status}");
                return Err(NoToken::Refused(message));
            }
        }
        let answer: Option<Answer> = serde_json::from_str(&text).ok();
        let is_done = |code: &Value| *code == 200 || *code == 0 || code == "200" || code == "0";
        let data = match answer {
            Some(Answer { code, data }) if is_done(&code) => serde_json::from_value(data).ok(),
            Some(Answer { code, .. }) if code == 401 || code == 403 => {
                return Err(NoToken::Refused(signed_out.to_owned()));
            }
            _ => None,
        };
        data.ok_or_else(|| {
            let message = "Your Coding Plan's key was refused. Sign in again in ZCode.";
            NoToken::Refused(message.to_owned())
        })
    }
}

fn encode(part: &str) -> String {
    urlencoding::encode(part).into_owned()
}

fn keys_url(login: &Login, place: &Place) -> String {
    format!(
        "{}/api/biz/v1/organization/{}/projects/{}/api_keys",
        origin(login.family),
        encode(&place.organization),
        encode(&place.project)
    )
}

/// The account, as the console has it.
#[derive(Deserialize)]
struct Customer {
    organizations: Vec<Organization>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Organization {
    #[serde(default)]
    organization_id: Option<String>,
    #[serde(default)]
    organization_name: Option<String>,
    #[serde(default)]
    projects: Option<Vec<Project>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Project {
    #[serde(default)]
    project_id: Option<String>,
    #[serde(default)]
    project_name: Option<String>,
    #[serde(default)]
    project_type: Value,
}

impl Project {
    fn is_a_team_s(&self) -> bool {
        let kind = match &self.project_type {
            Value::String(kind) => kind.trim().to_owned(),
            kind => kind.to_string(),
        };
        kind == TEAM_PROJECT
    }
}

impl Customer {
    /// The organization and the project a plan is in: that of `team`, or else the
    /// account's own. A team is never made up for by another project.
    fn project(self, team: Option<&Team>) -> Option<(String, String)> {
        let mut all = Vec::new();
        for organization in self.organizations {
            let Some(id) = organization.organization_id else {
                continue;
            };
            let is_own = is_called(&organization.organization_name, OWN_ORGANIZATION);
            for project in organization.projects.unwrap_or_default() {
                let is_a_team_s = project.is_a_team_s();
                let Some(project_id) = project.project_id else {
                    continue;
                };
                match team {
                    Some(team) if id == team.organization && project_id == team.project => {
                        return Some((id, project_id));
                    }
                    None if !is_a_team_s => {
                        let is_own_project = is_called(&project.project_name, OWN_PROJECT);
                        all.push((!is_own, id.clone(), !is_own_project, project_id));
                    }
                    _ => {}
                }
            }
        }
        // The account's own organization, else the first one, and the same in it.
        let organization = all.iter().min_by_key(|found| found.0)?.1.clone();
        let its = all.into_iter().filter(|found| found.1 == organization);
        let project = its.min_by_key(|found| found.2)?.3;
        Some((organization, project))
    }
}

fn is_called(name: &Option<String>, by: &str) -> bool {
    name.as_deref().is_some_and(|name| name.contains(by))
}

#[cfg(test)]
pub(super) mod tests {
    use std::collections::VecDeque;

    use super::*;

    /// A console that answers what a test says, one after the other.
    #[derive(Default)]
    pub(in crate::drivers::zcode) struct FakeConsole {
        answers: Mutex<VecDeque<Result<(u16, String), String>>>,
        /// The addresses, without their origin, with the `Authorization`.
        asked: Mutex<Vec<(String, String)>>,
    }

    impl FakeConsole {
        pub(in crate::drivers::zcode) fn answers(&self, data: Value) {
            let answer = json!({ "code": 200, "data": data }).to_string();
            self.answers.lock().unwrap().push_back(Ok((200, answer)));
        }

        fn fails(&self, status: u16) {
            self.answers.lock().unwrap().push_back(Ok((status, String::new())));
        }

        fn is_away(&self) {
            self.answers.lock().unwrap().push_back(Err("no route".to_owned()));
        }

        /// The key of the project `id`, and `token` for it.
        pub(in crate::drivers::zcode) fn has_a_plan(&self, token: &str) {
            self.answers(json!({ "organizations": [
                { "organizationId": "o1", "organizationName": "Ours", "projects": [
                    { "projectId": "p1", "projectName": "Team", "projectType": 2 },
                    { "projectId": "p2", "projectName": "Other", "projectType": "1" },
                ] },
                { "organizationId": "o2", "organizationName": "7的默认机构", "projects": [
                    { "projectId": "p3", "projectName": "Other" },
                    { "projectId": "p4", "projectName": "默认项目" },
                ] },
            ] }));
            self.answers(json!([
                { "name": "mine", "apiKey": "k0" },
                { "name": "zcode-api-key", "apiKey": "k1" },
                { "name": "zcode-team-api-key", "keyType": 2, "apiKey": "k2" },
            ]));
            self.issues(token, 3600);
        }

        fn issues(&self, token: &str, seconds: u64) {
            self.answers(json!({
                "accessToken": token, "tokenType": "Bearer", "expiresIn": seconds, "expiresAt": 1,
            }));
        }

        fn asked(&self) -> Vec<(String, String)> {
            std::mem::take(&mut *self.asked.lock().unwrap())
        }
    }

    #[async_trait]
    impl Console for FakeConsole {
        async fn ask(
            &self,
            url: &str,
            headers: &[(&str, String)],
            _body: Option<String>,
        ) -> Result<(u16, String), String> {
            let path = url.splitn(4, '/').nth(3).unwrap_or_default();
            let by = headers.iter().find(|(name, _)| *name == "Authorization");
            let by = by.map(|(_, value)| value.clone()).unwrap_or_default();
            self.asked.lock().unwrap().push((path.to_owned(), by));
            let answer = self.answers.lock().unwrap().pop_front();
            answer.unwrap_or_else(|| panic!("nothing to answer to {url}"))
        }
    }

    fn login(token: &str) -> Login {
        Login {
            family: Family::Zai,
            token: token.to_owned(),
            team: None,
            account: None,
        }
    }

    fn setup() -> (Arc<FakeConsole>, Tokens) {
        let console = Arc::new(FakeConsole::default());
        let tokens = Tokens::new(console.clone());
        (console, tokens)
    }

    fn refusal(error: NoToken) -> String {
        match error {
            NoToken::Refused(message) => message,
            NoToken::Unreachable(message) => panic!("unreachable: {message}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_sign_in_is_traded_for_a_token_that_is_used_while_it_holds() {
        let (console, tokens) = setup();
        console.has_a_plan("t1");
        let login = login("me");
        assert_eq!(tokens.get(&login, None).await.as_deref(), Ok("t1"));
        let keys = "api/biz/v1/organization/o2/projects/p4/api_keys";
        let asked = |path: &str, by: &str| (path.to_owned(), by.to_owned());
        assert_eq!(
            console.asked(),
            [
                asked("api/biz/customer/getCustomerInfo", "me"),
                asked(keys, "Bearer me"),
                asked(&format!("{keys}/k1/access_tokens"), "Bearer me"),
            ]
        );
        assert_eq!(tokens.get(&login, None).await.as_deref(), Ok("t1"));
        assert!(console.asked().is_empty());

        // Two minutes before it is over there is another, from the same key.
        tokio::time::advance(Duration::from_secs(3600 - 119)).await;
        console.issues("t2", 3600);
        assert_eq!(tokens.get(&login, None).await.as_deref(), Ok("t2"));
        assert_eq!(console.asked().len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_token_that_was_refused_is_replaced_once() {
        let (console, tokens) = setup();
        console.has_a_plan("t1");
        let login = login("me");
        tokens.get(&login, None).await.unwrap();
        console.issues("t2", 3600);
        let refused = fingerprint("t1");
        assert_eq!(tokens.get(&login, Some(&refused)).await.as_deref(), Ok("t2"));
        // Another conversation was refused the same one.
        assert_eq!(tokens.get(&login, Some(&refused)).await.as_deref(), Ok("t2"));
    }

    #[tokio::test(start_paused = true)]
    async fn an_old_token_goes_on_when_the_console_is_away() {
        let (console, tokens) = setup();
        console.has_a_plan("t1");
        let login = login("me");
        tokens.get(&login, None).await.unwrap();
        tokio::time::advance(Duration::from_secs(3600 - 60)).await;
        console.is_away();
        assert_eq!(tokens.get(&login, None).await.as_deref(), Ok("t1"));
        assert_eq!(tokens.get(&login, None).await.as_deref(), Ok("t1"), "not asked at once");
        tokio::time::advance(Duration::from_secs(61)).await;
        console.fails(503);
        let over = tokens.get(&login, None).await.unwrap_err();
        assert!(matches!(over, NoToken::Unreachable(_)), "{over:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_sign_in_that_ran_out_says_to_sign_in_again() {
        let (console, tokens) = setup();
        console.fails(401);
        let error = refusal(tokens.get(&login("me"), None).await.unwrap_err());
        assert!(error.contains("Sign in again in ZCode"), "{error}");

        // Somebody else, whose key isn't there: the first one's place is forgotten.
        console.answers(json!({ "organizations": [
            { "organizationId": "o", "projects": [{ "projectId": "p" }] },
        ] }));
        console.answers(json!([]));
        let error = refusal(tokens.get(&login("you"), None).await.unwrap_err());
        assert!(error.contains("Open the ZCode app once"), "{error}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_team_s_key_comes_from_its_own_project() {
        let (console, tokens) = setup();
        console.has_a_plan("t1");
        let team = |project: &str| Login {
            family: Family::BigModel,
            team: Some(Team {
                organization: "o1".to_owned(),
                project: project.to_owned(),
                product: None,
            }),
            ..login("me")
        };
        assert_eq!(tokens.get(&team("p1"), None).await.as_deref(), Ok("t1"));
        let keys = "api/biz/v1/organization/o1/projects/p1/api_keys";
        let asked = console.asked();
        assert_eq!(asked[1], (keys.to_owned(), "me".to_owned()));
        assert_eq!(asked[2].0, format!("{keys}/k2/access_tokens"));

        console.answers(json!({ "organizations": [
            { "organizationId": "o1", "projects": [{ "projectId": "p1" }] },
        ] }));
        let error = refusal(tokens.get(&team("p9"), None).await.unwrap_err());
        assert!(error.contains("choose the plan again"), "{error}");
    }
}
