//! codex driver: `auth` (task D3).
//!
//! Sign-in state and in-app sign-in over the app-server the instance's
//! sessions use (a pool lease for its [`ResolvedLaunch`]; DESIGN §8A, §16.3,
//! §16.9):
//!
//! - [`CodexAuthProbe`] reads `account/read`. A ChatGPT login is signed in
//!   (its rate limits go to the usage-limit evidence on the way); an API key
//!   is not validated by Codex, so one cheap authenticated request
//!   (`model/list`) decides; no account where Codex requires OpenAI auth is
//!   signed out. Anything that can't be read is `unknown`, never signed out.
//! - [`CodexAccountLogin`] starts `account/login/start`: the browser flow on
//!   this machine, the device code for a remote one. Browser logins are
//!   serialized process-wide (Codex's callback listens on the fixed port
//!   1455). `account/login/completed` ends the attempt; a success drains the
//!   key's process (the new credential is read at start) and probes again.
//!   Cancel sends `account/login/cancel`, holding the process and the
//!   browser port until it has been sent (a racing waiter releases
//!   neither). Codeg never calls
//!   `account/logout` here.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};

use async_trait::async_trait;
use chrono::Utc;
use codeg_protocol::agent::{AuthState, Failure, FailureClass, ResolvedLaunch, SignInInteraction};
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, Notify, OwnedMutexGuard};

use super::limits::{pool_failure, provider_of, record_rate_limits, request_failure};
use super::pool::{CodexPool, DrainReason, ServerLease};
use super::requests::invalid_input;
use super::transport::{EventKind, TransportEvent};
use super::types::{
    Account, AccountLoginCancel, AccountLoginStart, AccountRateLimitsRead, AccountRead,
    CancelLoginAccountParams, GetAccountParams, LoginAccountParams, LoginAccountResponse,
    ModelList, ModelListParams, RpcError, ServerNotification,
};
use crate::driver::{
    AccountIdentity, AccountLogin, AuthProbe, AuthReport, DriverError, LoginAttempt, LoginStart,
};

/// The one browser sign-in this process runs at a time.
static BROWSER_LOGIN: LazyLock<Arc<tokio::sync::Mutex<()>>> =
    LazyLock::new(|| Arc::new(tokio::sync::Mutex::new(())));

/// Reads whether an instance is signed in.
#[derive(Debug, Clone)]
pub struct CodexAuthProbe {
    pool: CodexPool,
}

impl CodexAuthProbe {
    pub fn new(pool: CodexPool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl AuthProbe for CodexAuthProbe {
    async fn probe(&self, launch: &ResolvedLaunch) -> AuthReport {
        match self.pool.acquire(launch).await {
            Ok(lease) => probe_lease(&lease, launch).await,
            Err(_) => AuthReport::default(),
        }
    }
}

/// [`CodexAuthProbe::probe`] over a lease already held.
pub async fn probe_lease(lease: &ServerLease, launch: &ResolvedLaunch) -> AuthReport {
    let transport = lease.transport();
    let Ok(read) = transport
        .call::<AccountRead>(&GetAccountParams::default())
        .await
    else {
        return AuthReport::default();
    };
    let state = match &read.account {
        Some(Account::Chatgpt(account)) => {
            if let Ok(limits) = transport.call::<AccountRateLimitsRead>(&()).await {
                record_rate_limits(
                    &launch.credential_binding,
                    provider_of(launch),
                    &limits,
                    Utc::now(),
                );
            }
            let identity = chatgpt_identity(
                account.email.as_deref(),
                account.workspace_name.as_deref(),
            );
            return AuthReport {
                state: AuthState::SignedIn,
                account: identity,
                expires_at: None,
            };
        }
        Some(Account::AmazonBedrock(_) | Account::Gcp(_)) => AuthState::SignedIn,
        // Codex doesn't validate an API key at login, and a provider that
        // needs no OpenAI login may still need its own key.
        Some(Account::ApiKey(_)) => validate(lease).await,
        None if !read.requires_openai_auth => validate(lease).await,
        None => AuthState::SignedOut,
        Some(Account::Unknown(_)) => AuthState::Unknown,
    };
    AuthReport {
        state,
        account: None,
        expires_at: None,
    }
}

/// One cheap authenticated request: unauthorized = signed out.
async fn validate(lease: &ServerLease) -> AuthState {
    let params = ModelListParams {
        limit: Some(1),
        ..Default::default()
    };
    match lease.transport().call::<ModelList>(&params).await {
        Ok(_) => AuthState::SignedIn,
        Err(error) => match error.rpc() {
            Some(rpc) if is_unauthorized(rpc) => AuthState::SignedOut,
            _ => AuthState::Unknown,
        },
    }
}

fn is_unauthorized(error: &RpcError) -> bool {
    let info = error.data.as_ref().and_then(|data| data.get("codexErrorInfo"));
    let status = info
        .and_then(|info| info.as_object())
        .and_then(|info| info.values().next())
        .and_then(|inner| inner.get("httpStatusCode"))
        .and_then(|status| status.as_u64());
    let lower = error.message.to_lowercase();
    info.and_then(|info| info.as_str()) == Some("unauthorized")
        || status == Some(401)
        || lower.contains("401 unauthorized")
        || lower.contains("invalid api key")
}

/// The ChatGPT login's identity: a digest of the user and workspace, never
/// the address itself.
fn chatgpt_identity(email: Option<&str>, workspace: Option<&str>) -> Option<AccountIdentity> {
    let email = email.map(str::trim).filter(|email| !email.is_empty())?;
    let mut hasher = Sha256::new();
    hasher.update(b"codex-chatgpt\0");
    hasher.update(email.to_lowercase().as_bytes());
    hasher.update(b"\0");
    hasher.update(workspace.unwrap_or_default().as_bytes());
    Some(AccountIdentity(format!("codex:{:x}", hasher.finalize())))
}

/// In-app sign-in.
#[derive(Debug, Clone)]
pub struct CodexAccountLogin {
    pool: CodexPool,
    browser_lock: Arc<tokio::sync::Mutex<()>>,
}

impl CodexAccountLogin {
    /// Browser logins serialized with every other one in the process.
    pub fn new(pool: CodexPool) -> Self {
        Self::with_browser_lock(pool, BROWSER_LOGIN.clone())
    }

    /// Browser logins serialized by `browser_lock` (tests).
    pub fn with_browser_lock(pool: CodexPool, browser_lock: Arc<tokio::sync::Mutex<()>>) -> Self {
        Self { pool, browser_lock }
    }
}

#[async_trait]
impl AccountLogin for CodexAccountLogin {
    async fn begin(
        &self,
        launch: &ResolvedLaunch,
        remote: bool,
    ) -> Result<LoginStart, DriverError> {
        let guard = if remote {
            None
        } else {
            Some(self.browser_lock.clone().try_lock_owned().map_err(|_| {
                invalid_input(
                    "Another Codex browser sign-in is in progress (it listens on port 1455). \
                     Finish or cancel it first.",
                )
            })?)
        };
        let lease = self
            .pool
            .acquire(launch)
            .await
            .map_err(|error| DriverError::failed(pool_failure(&error)))?;
        // Subscribed before the start, so a quick completion isn't missed.
        let events = lease.transport().subscribe_process();
        let params = if remote {
            LoginAccountParams::ChatgptDeviceCode
        } else {
            LoginAccountParams::Chatgpt
        };
        let started = lease
            .transport()
            .call::<AccountLoginStart>(&params)
            .await
            .map_err(|error| DriverError::failed(request_failure(&error)))?;
        let (login_id, interaction) = match started {
            LoginAccountResponse::Chatgpt(started) => (
                started.login_id,
                SignInInteraction::Browser {
                    url: started.auth_url,
                },
            ),
            LoginAccountResponse::ChatgptDeviceCode(started) => (
                started.login_id,
                SignInInteraction::DeviceCode {
                    url: started.verification_url,
                    user_code: started.user_code,
                },
            ),
            LoginAccountResponse::ApiKey(_) | LoginAccountResponse::Unknown(_) => {
                return Err(invalid_input(
                    "codex app-server started no ChatGPT sign-in to follow",
                ))
            }
        };
        let attempt = CodexLoginAttempt {
            pool: self.pool.clone(),
            launch: launch.clone(),
            login_id,
            held: Mutex::new(Some(Held {
                lease,
                browser: guard,
            })),
            events: tokio::sync::Mutex::new(events),
            stored: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
            cancel: Notify::new(),
        };
        Ok(LoginStart {
            interaction,
            attempt: Arc::new(attempt),
        })
    }
}

/// One sign-in under way.
struct CodexLoginAttempt {
    pool: CodexPool,
    launch: ResolvedLaunch,
    login_id: String,
    /// The process and the browser port, until the login ends. Taken whole
    /// by whoever ends it ([`Self::take_held`]): `wait` on a completion, or
    /// `cancel`, which keeps both until `account/login/cancel` has been sent.
    held: Mutex<Option<Held>>,
    events: tokio::sync::Mutex<mpsc::UnboundedReceiver<TransportEvent>>,
    /// Codex has the new credential ([`LoginAttempt::stored`]).
    stored: AtomicBool,
    cancelled: AtomicBool,
    cancel: Notify,
}

/// What a running login holds.
struct Held {
    /// The process the login runs in.
    lease: ServerLease,
    /// The browser port (1455), for a browser login.
    browser: Option<OwnedMutexGuard<()>>,
}

impl CodexLoginAttempt {
    fn take_held(&self) -> Option<Held> {
        self.held
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take()
    }

    fn cancelled_error(&self) -> DriverError {
        DriverError::failed(Failure::new(FailureClass::Auth, "Codex sign-in was cancelled"))
    }

    /// Wait for this login's `account/login/completed`.
    async fn completion(&self) -> Result<(), DriverError> {
        let mut events = self.events.lock().await;
        loop {
            if self.cancelled.load(Ordering::SeqCst) {
                return Err(self.cancelled_error());
            }
            let event = tokio::select! {
                event = events.recv() => event,
                _ = self.cancel.notified() => return Err(self.cancelled_error()),
            };
            let Some(event) = event else {
                return Err(closed());
            };
            match event.kind {
                EventKind::Notification(ServerNotification::AccountLoginCompleted(done))
                    if done.login_id.as_deref().is_none_or(|id| id == self.login_id) =>
                {
                    if done.success {
                        return Ok(());
                    }
                    let message = done
                        .error
                        .filter(|error| !error.trim().is_empty())
                        .unwrap_or_else(|| "Codex sign-in failed".to_owned());
                    return Err(DriverError::failed(Failure::new(FailureClass::Auth, message)));
                }
                EventKind::Closed(_) => return Err(closed()),
                _ => {}
            }
        }
    }
}

fn closed() -> DriverError {
    let mut failure = Failure::new(
        FailureClass::Transport,
        "codex app-server exited during sign-in",
    );
    failure.retryable = true;
    DriverError::failed(failure)
}

#[async_trait]
impl LoginAttempt for CodexLoginAttempt {
    async fn submit_code(&self, _code: &str) -> Result<(), DriverError> {
        // Both flows finish on OpenAI's side; there is no code to paste.
        Err(DriverError::Unsupported {
            op: "submitting a sign-in code to Codex",
        })
    }

    async fn wait(&self) -> Result<AuthReport, DriverError> {
        let outcome = self.completion().await;
        // `cancel` got there first: it owns the process and the port until
        // Codex has been told, and the attempt is cancelled.
        let Some(Held { lease, browser }) = self.take_held() else {
            return Err(outcome.err().unwrap_or_else(|| self.cancelled_error()));
        };
        // The attempt is over: the browser port is free again.
        drop(browser);
        outcome?;
        self.stored.store(true, Ordering::SeqCst);
        // The new credential is read when a process starts: retire this one,
        // and read the sign-in back from a fresh one.
        self.pool.drain(lease.key(), DrainReason::Reauth);
        drop(lease);
        let lease = self
            .pool
            .acquire(&self.launch)
            .await
            .map_err(|error| DriverError::failed(pool_failure(&error)))?;
        Ok(probe_lease(&lease, &self.launch).await)
    }

    async fn cancel(&self) {
        // Take the process and the port before anything else, so the waiter
        // can't release them while the cancel is on its way.
        let held = self.take_held();
        self.cancelled.store(true, Ordering::SeqCst);
        if let Some(held) = &held {
            let params = CancelLoginAccountParams {
                login_id: self.login_id.clone(),
            };
            let _ = held
                .lease
                .transport()
                .call::<AccountLoginCancel>(&params)
                .await;
        }
        self.cancel.notify_one();
        // Only now is the port free (and the process released).
        drop(held);
    }

    fn stored(&self) -> bool {
        self.stored.load(Ordering::SeqCst)
    }
}

/// A scripted app-server for the auth and trust tests: answers each frame
/// the client writes with whatever the script returns. Never runs a binary;
/// paths are fixtures and are never touched.
#[cfg(test)]
pub(super) mod test_server {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};
    use std::time::SystemTime;

    use codeg_protocol::agent::{AgentInstanceId, CredentialBinding, ResolvedLaunch};
    use codeg_protocol::models::agent::AgentType;
    use serde_json::{json, Value};

    use crate::driver::process::LaunchSpec;
    use crate::drivers::codex::pool::{
        CodexPool, PoolConfig, ServerSpawner, APP_SERVER, CODEX_HOME_ENV,
    };
    use crate::drivers::codex::transport::testing::FakeServer;
    use crate::drivers::codex::transport::{CodexTransport, TransportConfig};

    pub(crate) type Script = Arc<dyn Fn(&Value) -> Vec<Value> + Send + Sync>;

    pub(crate) struct ScriptedSpawner {
        script: Script,
        frames: Arc<Mutex<Vec<Value>>>,
        spawns: AtomicUsize,
    }

    impl ScriptedSpawner {
        /// Every frame the client wrote after the handshake, all servers.
        pub(crate) fn frames(&self) -> Vec<Value> {
            self.frames.lock().unwrap().clone()
        }

        /// The methods the client called, in order.
        pub(crate) fn methods(&self) -> Vec<String> {
            self.frames()
                .iter()
                .filter_map(|frame| frame["method"].as_str().map(str::to_owned))
                .collect()
        }

        pub(crate) fn spawns(&self) -> usize {
            self.spawns.load(Ordering::SeqCst)
        }
    }

    impl ServerSpawner for ScriptedSpawner {
        fn spawn(&self, _spec: &LaunchSpec) -> std::io::Result<CodexTransport> {
            self.spawns.fetch_add(1, Ordering::SeqCst);
            let (transport, mut server) = FakeServer::pair(TransportConfig::default());
            let script = self.script.clone();
            let frames = self.frames.clone();
            tokio::spawn(async move {
                server.handshake().await;
                while let Some(frame) = server.recv_eof().await {
                    frames.lock().unwrap().push(frame.clone());
                    for reply in script(&frame) {
                        server.send(reply).await;
                    }
                }
                server.hang_up().await;
            });
            Ok(transport)
        }

        fn program_mtime(&self, _program: &Path) -> Option<SystemTime> {
            None
        }
    }

    pub(crate) fn pool(script: Script) -> (CodexPool, Arc<ScriptedSpawner>) {
        let spawner = Arc::new(ScriptedSpawner {
            script,
            frames: Arc::new(Mutex::new(Vec::new())),
            spawns: AtomicUsize::new(0),
        });
        let pool = CodexPool::with_spawner(PoolConfig::default(), spawner.clone());
        (pool, spawner)
    }

    /// A launch under a fixture home (never read).
    pub(crate) fn launch(binding: &str) -> ResolvedLaunch {
        let home = "/fixture/codex-home";
        ResolvedLaunch {
            instance: AgentInstanceId::default_for(AgentType::Codex),
            program: PathBuf::from("/fixture/bin/codex"),
            args: vec![
                APP_SERVER.to_owned(),
                "-c".to_owned(),
                r#"cli_auth_credentials_store="file""#.to_owned(),
            ],
            env_set: BTreeMap::from([(CODEX_HOME_ENV.to_owned(), home.to_owned())]),
            env_remove: Vec::new(),
            home: BTreeMap::from([(CODEX_HOME_ENV.to_owned(), PathBuf::from(home))]),
            credential_binding: CredentialBinding::new(binding),
            provider_binding: None,
        }
    }

    pub(crate) fn result(frame: &Value, result: Value) -> Value {
        json!({"id": frame["id"], "result": result})
    }

    pub(crate) fn error(frame: &Value, error: Value) -> Value {
        json!({"id": frame["id"], "error": error})
    }
}

#[cfg(test)]
mod tests {
    use super::test_server::{self, error, result, Script};
    use super::*;
    use crate::usage_limits;
    use serde_json::{json, Value};

    fn chatgpt_account() -> Value {
        json!({"account": {"type": "chatgpt", "email": "user@example.com", "planType": "plus",
                           "workspaceName": null},
               "requiresOpenaiAuth": true})
    }

    fn blocked_limits() -> Value {
        json!({
            "rateLimits": {
                "limitId": "codex", "limitName": null,
                "primary": {"usedPercent": 100.0, "windowDurationMins": 300,
                            "resetsAt": Utc::now().timestamp() + 3600},
                "secondary": null, "credits": null, "planType": "plus",
                "rateLimitReachedType": "primary"
            },
            "rateLimitsByLimitId": null,
            "ordinaryUsageAllowed": false
        })
    }

    fn script(answer: impl Fn(&str, &Value) -> Vec<Value> + Send + Sync + 'static) -> Script {
        Arc::new(move |frame: &Value| match frame["method"].as_str() {
            Some(method) if frame.get("id").is_some() => answer(method, frame),
            _ => Vec::new(),
        })
    }

    #[tokio::test]
    async fn a_chatgpt_login_is_signed_in_and_feeds_the_evidence() {
        let (pool, spawner) = test_server::pool(script(|method, frame| match method {
            "account/read" => vec![result(frame, chatgpt_account())],
            "account/rateLimits/read" => vec![result(frame, blocked_limits())],
            _ => vec![error(frame, json!({"code": -32601, "message": "no"}))],
        }));
        let launch = test_server::launch("codex:auth-probe-chatgpt");
        let report = CodexAuthProbe::new(pool).probe(&launch).await;
        assert_eq!(report.state, AuthState::SignedIn);
        let identity = report.account.expect("an identity");
        assert!(identity.0.starts_with("codex:"));
        assert!(!identity.0.contains("example.com"));
        assert_eq!(spawner.methods(), ["account/read", "account/rateLimits/read"]);
        assert!(usage_limits::is_exhausted(&launch.credential_binding, "openai", None)
            .is_exhausted());
    }

    #[tokio::test]
    async fn an_api_key_is_checked_with_one_request() {
        for (models, expected) in [
            (Ok(json!({"data": [], "nextCursor": null})), AuthState::SignedIn),
            (
                Err(json!({"code": -32603, "message": "unexpected status 401 Unauthorized: Invalid API key"})),
                AuthState::SignedOut,
            ),
            (Err(json!({"code": -32603, "message": "boom"})), AuthState::Unknown),
        ] {
            let (pool, spawner) = test_server::pool(script(move |method, frame| match method {
                "account/read" => vec![result(
                    frame,
                    json!({"account": {"type": "apiKey"}, "requiresOpenaiAuth": true}),
                )],
                "model/list" => vec![match &models {
                    Ok(list) => result(frame, list.clone()),
                    Err(rpc) => error(frame, rpc.clone()),
                }],
                _ => Vec::new(),
            }));
            let report = CodexAuthProbe::new(pool)
                .probe(&test_server::launch("codex:auth-probe-key"))
                .await;
            assert_eq!(report.state, expected);
            assert_eq!(report.account, None);
            assert_eq!(spawner.methods(), ["account/read", "model/list"]);
        }
    }

    #[tokio::test]
    async fn no_account_where_codex_requires_one_is_signed_out() {
        let (pool, _) = test_server::pool(script(|method, frame| match method {
            "account/read" => vec![result(
                frame,
                json!({"account": null, "requiresOpenaiAuth": true}),
            )],
            _ => Vec::new(),
        }));
        let report = CodexAuthProbe::new(pool)
            .probe(&test_server::launch("codex:auth-probe-none"))
            .await;
        assert_eq!(report.state, AuthState::SignedOut);
    }

    fn login_script() -> Script {
        script(|method, frame| match method {
            "account/login/start" if frame["params"]["type"] == "chatgpt" => vec![result(
                frame,
                json!({"type": "chatgpt", "loginId": "login-browser",
                       "authUrl": "https://auth.example/authorize"}),
            )],
            "account/login/start" => vec![result(
                frame,
                json!({"type": "chatgptDeviceCode", "loginId": "login-device",
                       "verificationUrl": "https://auth.example/device", "userCode": "ABCD-1234"}),
            )],
            "account/login/cancel" => vec![result(frame, json!({"status": "canceled"}))],
            _ => Vec::new(),
        })
    }

    #[tokio::test]
    async fn browser_logins_are_serialized_and_device_codes_are_not() {
        let (pool, spawner) = test_server::pool(login_script());
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        let login = CodexAccountLogin::with_browser_lock(pool, lock);
        let launch = test_server::launch("codex:auth-login-serial");

        let first = login.begin(&launch, false).await.expect("first browser login");
        assert_eq!(
            first.interaction,
            SignInInteraction::Browser {
                url: "https://auth.example/authorize".to_owned()
            }
        );
        let second = login.begin(&launch, false).await;
        assert!(matches!(second, Err(DriverError::Failed(_))));

        // A remote sign-in uses no port: it runs alongside.
        let device = login.begin(&launch, true).await.expect("device code");
        assert_eq!(
            device.interaction,
            SignInInteraction::DeviceCode {
                url: "https://auth.example/device".to_owned(),
                user_code: "ABCD-1234".to_owned()
            }
        );

        // Cancelling frees the port and tells Codex.
        first.attempt.cancel().await;
        assert!(first.attempt.wait().await.is_err());
        let cancel = spawner
            .frames()
            .into_iter()
            .find(|frame| frame["method"] == "account/login/cancel")
            .expect("account/login/cancel");
        assert_eq!(cancel["params"], json!({"loginId": "login-browser"}));
        let again = login.begin(&launch, false).await;
        assert!(again.is_ok());
        assert!(!spawner.methods().iter().any(|method| method == "account/logout"));
        assert!(first.attempt.submit_code("x").await.is_err());
    }

    #[tokio::test]
    async fn a_completed_login_drains_the_process_and_probes_again() {
        let (pool, spawner) = test_server::pool(script(|method, frame| match method {
            "account/login/start" => vec![
                result(
                    frame,
                    json!({"type": "chatgptDeviceCode", "loginId": "login-1",
                           "verificationUrl": "https://auth.example/device", "userCode": "WXYZ"}),
                ),
                json!({"method": "account/login/completed",
                       "params": {"loginId": "login-1", "success": true, "error": null}}),
            ],
            "account/read" => vec![result(frame, chatgpt_account())],
            "account/rateLimits/read" => {
                vec![error(frame, json!({"code": -32603, "message": "no"}))]
            }
            _ => Vec::new(),
        }));
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        let login = CodexAccountLogin::with_browser_lock(pool, lock);
        let launch = test_server::launch("codex:auth-login-complete");
        let start = login.begin(&launch, true).await.unwrap();
        let report = start.attempt.wait().await.unwrap();
        assert_eq!(report.state, AuthState::SignedIn);
        // The login's process was drained: the probe ran on a new one.
        assert_eq!(spawner.spawns(), 2);
    }

    #[tokio::test]
    async fn a_failed_login_reports_codexs_error() {
        let (pool, _) = test_server::pool(script(|method, frame| match method {
            "account/login/start" => vec![
                result(
                    frame,
                    json!({"type": "chatgpt", "loginId": "login-2",
                           "authUrl": "https://auth.example/authorize"}),
                ),
                json!({"method": "account/login/completed",
                       "params": {"loginId": "login-2", "success": false,
                                  "error": "Login was not completed"}}),
            ],
            _ => Vec::new(),
        }));
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        let login = CodexAccountLogin::with_browser_lock(pool, lock.clone());
        let start = login
            .begin(&test_server::launch("codex:auth-login-failed"), false)
            .await
            .unwrap();
        match start.attempt.wait().await {
            Err(DriverError::Failed(failure)) => {
                assert_eq!(failure.class, FailureClass::Auth);
                assert_eq!(failure.message, "Login was not completed");
            }
            other => panic!("expected a failure, got {other:?}"),
        }
        // The port is free again.
        assert!(lock.try_lock().is_ok());
    }

    #[tokio::test]
    async fn cancel_keeps_the_port_until_codex_is_told_while_wait_races_it() {
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        // Whether the port was still held when Codex got the cancel.
        let held_at_cancel = Arc::new(Mutex::new(None::<bool>));
        let (port, seen) = (lock.clone(), held_at_cancel.clone());
        let (pool, spawner) = test_server::pool(script(move |method, frame| match method {
            "account/login/start" => vec![result(
                frame,
                json!({"type": "chatgpt", "loginId": "login-race",
                       "authUrl": "https://auth.example/authorize"}),
            )],
            "account/login/cancel" => {
                *seen.lock().unwrap() = Some(port.try_lock().is_err());
                // Codex ends the login before it answers the cancel: the
                // waiter wakes while the cancel is still on its way.
                vec![
                    json!({"method": "account/login/completed",
                           "params": {"loginId": "login-race", "success": false,
                                      "error": "Login was cancelled"}}),
                    result(frame, json!({"status": "canceled"})),
                ]
            }
            _ => Vec::new(),
        }));
        let login = CodexAccountLogin::with_browser_lock(pool, lock.clone());
        let start = login
            .begin(&test_server::launch("codex:auth-login-race"), false)
            .await
            .unwrap();
        let attempt = start.attempt.clone();
        let waiter = tokio::spawn(async move { attempt.wait().await });
        // Let the waiter block on the login's events first.
        tokio::task::yield_now().await;
        start.attempt.cancel().await;

        assert!(waiter.await.expect("the waiter").is_err());
        assert_eq!(*held_at_cancel.lock().unwrap(), Some(true));
        // Released once the cancel was sent, exactly once.
        assert!(lock.try_lock().is_ok());
        let cancels = spawner
            .methods()
            .into_iter()
            .filter(|method| method == "account/login/cancel")
            .count();
        assert_eq!(cancels, 1);
        // The login's process wasn't drained or replaced by the waiter.
        assert_eq!(spawner.spawns(), 1);
    }
}
