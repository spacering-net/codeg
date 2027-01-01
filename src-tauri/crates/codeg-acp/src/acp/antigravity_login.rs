//! Browser-free ("headless") Google sign-in for Antigravity, as its
//! [`AccountLogin`].
//!
//! # The flow
//!
//! `agy acp --login` is the CLI's own terminal sign-in. It prints a Google
//! consent URL and waits on stdin for either the authorization code or the
//! full address the browser lands on:
//!
//! ```text
//! Open this link in a browser to log in with Google:
//!
//!   https://accounts.google.com/o/oauth2/auth?...
//!
//! Then paste the authorization code, or the full URL of the page you land on,
//! and press Enter:
//! ```
//!
//! That is already exactly what a machine with no desktop needs, so codeg
//! drives the CLI's flow instead of reimplementing OAuth: it spawns
//! `agy acp --login` with the source's own program and environment, scrapes the
//! URL from stdout/stderr, shows it, and writes the pasted code back to the
//! child's stdin. The CLI exchanges the code and stores the credential in its
//! own store (the system keyring, or a file for a source with a folder of its
//! own: `folder_stores` of the catalog).
//!
//! One child takes one code. A refused one is followed by another child with a
//! link of its own ([`LoginAttempt::renewed`]).
//!
//! # Personal accounts only
//!
//! From agy 1.5.29 a Gemini Enterprise account is a business plan picked after
//! the one Google sign-in. `agy acp --login` is still the personal sign-in (the
//! consumer OAuth client, no plan step; it records `oauth-personal`), and with
//! a unified sign-in already stored — the CLI's own browser onboarding at
//! session start, or `agy login [--no-browser]`, which ends in a numbered plan
//! picker — it refuses before printing a link ("unified Google session is
//! active; run 'agy login' to sign in again", or "billing plan selection is
//! required; …").
//!
//! `agy login` does what it asks for, in a terminal, but it knows `~/.gemini`
//! alone, whatever `GEMINI_HOME` says. So that is where a refusal goes on in the
//! terminal; for any other folder it is said that this account can't be signed
//! in to there, or the login of another account would be replaced.
//!
//! The panel's auth-method choice still selects which credential the launch
//! consumes: `apply_antigravity_env_policy` filters `GEMINI_API_KEY` /
//! `GOOGLE_*` per method, while Google sign-in uses whatever the CLI stored.

use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use codeg_protocol::agent::{ResolvedLaunch, SignInFailure, SignInInteraction};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin};
use tokio::sync::{mpsc, watch, Mutex};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::acp::connection::{
    antigravity_gemini_dir_arg, antigravity_launch_env, resolve_antigravity_launch_gemini_home,
};
use crate::acp::error::AcpError;
use crate::acp::file_system_runtime::child_home_dir;
use crate::agent_auth::hooks::LoginCheck;
use crate::agents::history_group::normalized_real_path;
use crate::commands::acp::launch_env_map;
use crate::driver::{AccountLogin, AuthReport, DriverError, LoginAttempt, LoginStart};
use crate::models::AgentType;
use crate::sources::own::LoginFiles;

/// How long the CLI gets to print its consent URL. The process is local; a
/// value this generous only covers a cold start on a loaded machine.
const URL_WAIT: Duration = Duration::from_secs(20);

/// How long the CLI gets to exchange the pasted code once it is entered.
const EXCHANGE_WAIT: Duration = Duration::from_secs(180);

/// 子进程退出后等待后台 stdout/stderr reader 排空剩余输出的宽限时间。
const OUTPUT_DRAIN_WAIT: Duration = Duration::from_secs(2);

const NO_CODE: &str = "Enter the authorization code or the full address the browser landed on.";
const SEVERAL_LINES: &str =
    "Paste a single-line authorization code or redirect URL without line breaks.";
const NOT_WAITING: &str = "this sign-in is no longer waiting; start it again";
const OWN_FOLDER_ONLY: &str = "agy signs this account in to ~/.gemini only";

/// Antigravity's in-app sign-in.
pub(crate) struct AntigravityLogin;

#[async_trait]
impl AccountLogin for AntigravityLogin {
    /// Always a link and a code to paste: the CLI has no other way, here or on
    /// another device.
    async fn begin(
        &self,
        launch: &ResolvedLaunch,
        _remote: bool,
    ) -> Result<LoginStart, DriverError> {
        let (child, url) = match open(launch).await {
            Ok(opened) => opened,
            Err(Refused { by_cli: false, message }) => return Err(failed(message)),
            Err(Refused { by_cli: true, message }) => {
                return Err(if is_usual_folder(launch) {
                    DriverError::Unsupported { op: "sign_in" }
                } else if asks_for_login(&message) {
                    DriverError::SignIn {
                        why: SignInFailure::OwnFolderOnly,
                        message: OWN_FOLDER_ONLY.to_owned(),
                    }
                } else {
                    failed(message)
                })
            }
        };
        let attempt = Attempt {
            launch: launch.clone(),
            child: Mutex::new(Some(child)),
            url: StdMutex::new(None),
            cancelled: CancellationToken::new(),
            stored: AtomicBool::new(false),
            ended: watch::channel(None).0,
        };
        Ok(LoginStart {
            interaction: SignInInteraction::PasteCode { url },
            attempt: Arc::new(attempt),
        })
    }
}

fn failed(message: impl Into<String>) -> DriverError {
    DriverError::SignIn {
        why: SignInFailure::Unknown,
        message: message.into(),
    }
}

/// Whether the CLI's own words send the user to `agy login`, or to the plan
/// that is picked there.
fn asks_for_login(message: &str) -> bool {
    message.contains("agy login") || message.contains("billing plan")
}

/// Whether `launch` runs in `~/.gemini`, the one folder `agy login` knows.
fn is_usual_folder(launch: &ResolvedLaunch) -> bool {
    let env = launch_env_map(launch);
    let home = child_home_dir(&env).map(|home| home.join(".gemini"));
    home.zip(resolve_antigravity_launch_gemini_home(&env))
        .is_some_and(|(usual, own)| normalized_real_path(&usual) == normalized_real_path(&own))
}

/// A child of `agy acp --login` that waits for a code.
struct Waiting {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: mpsc::UnboundedReceiver<String>,
    readers: [JoinHandle<()>; 2],
}

struct Attempt {
    launch: ResolvedLaunch,
    /// `None` while its code is exchanged, and once it is over. Held for as
    /// long as the exchange takes, so [`LoginAttempt::cancel`] returns when no
    /// child is left that could still store a login.
    child: Mutex<Option<Waiting>>,
    /// The link of the child that took the place of one whose code was
    /// refused.
    url: StdMutex<Option<String>>,
    cancelled: CancellationToken,
    stored: AtomicBool,
    /// How it ended: with a login, or why no code can be taken any more.
    ended: watch::Sender<Option<Result<(), String>>>,
}

#[async_trait]
impl LoginAttempt for Attempt {
    async fn submit_code(&self, code: &str) -> Result<(), DriverError> {
        let code = code.trim();
        if code.is_empty() {
            return Err(failed(NO_CODE));
        }
        if code.contains(['\r', '\n']) {
            return Err(failed(SEVERAL_LINES));
        }
        let mut slot = self.child.lock().await;
        let Some(waiting) = slot.take() else {
            return Err(failed(NOT_WAITING));
        };
        let message = match exchange(waiting, code, &self.cancelled).await {
            Ok(()) => {
                self.stored.store(true, Ordering::SeqCst);
                self.ended.send_replace(Some(Ok(())));
                return Ok(());
            }
            Err(message) => message,
        };
        if self.cancelled.is_cancelled() {
            return Err(failed(message));
        }
        let opened = tokio::select! {
            biased;
            () = self.cancelled.cancelled() => return Err(failed(message)),
            opened = open(&self.launch) => opened,
        };
        match opened {
            Ok((waiting, url)) => {
                *slot = Some(waiting);
                *self.url.lock().unwrap_or_else(PoisonError::into_inner) = Some(url);
            }
            Err(refused) => {
                self.ended.send_replace(Some(Err(refused.message)));
            }
        }
        Err(failed(message))
    }

    async fn wait(&self) -> Result<AuthReport, DriverError> {
        let mut ended = self.ended.subscribe();
        // The sender is `self`'s: it is there for as long as this waits.
        let outcome = match ended.wait_for(Option::is_some).await {
            Ok(outcome) => outcome.clone(),
            Err(_) => return Err(DriverError::Closed),
        };
        match outcome {
            Some(Ok(())) => Ok(LoginFiles.look(&self.launch).await),
            Some(Err(message)) => Err(failed(message)),
            None => Err(DriverError::Closed),
        }
    }

    async fn cancel(&self) {
        self.cancelled.cancel();
        if let Some(waiting) = self.child.lock().await.take() {
            kill(waiting).await;
        }
    }

    fn stored(&self) -> bool {
        self.stored.load(Ordering::SeqCst)
    }

    fn renewed(&self) -> Option<SignInInteraction> {
        let mut url = self.url.lock().unwrap_or_else(PoisonError::into_inner);
        url.take().map(|url| SignInInteraction::PasteCode { url })
    }
}

/// Why there is no link.
struct Refused {
    /// The CLI ended by itself, with these words.
    by_cli: bool,
    message: String,
}

impl From<AcpError> for Refused {
    fn from(error: AcpError) -> Self {
        Self {
            by_cli: false,
            message: error.to_string(),
        }
    }
}

/// A child for `launch`, and the link it printed.
async fn open(launch: &ResolvedLaunch) -> Result<(Waiting, String), Refused> {
    let mut waiting = spawn_login(launch)?;
    match wait_for_url(&mut waiting.lines).await {
        Ok(url) => Ok((waiting, url)),
        Err(refused) => {
            kill(waiting).await;
            Err(refused)
        }
    }
}

/// Write the code and wait for the CLI to store a login; its words when it
/// didn't.
async fn exchange(
    mut waiting: Waiting,
    code: &str,
    cancelled: &CancellationToken,
) -> Result<(), String> {
    // 清空 URL 行之后 CLI 已打印的交互提示文案（如 "Then paste the authorization code..."），
    // 避免后续失败时把提示语误当成错误信息展示给用户。
    while waiting.lines.try_recv().is_ok() {}

    let Some(mut stdin) = waiting.stdin.take() else {
        kill(waiting).await;
        return Err("agy acp --login closed stdin".to_owned());
    };
    if let Err(error) = write_line(&mut stdin, code).await {
        drop(stdin);
        kill(waiting).await;
        return Err(error.to_string());
    }
    // 写入一行后关闭 stdin，显式通知 CLI 输入已结束。
    drop(stdin);

    let ended = tokio::select! {
        ended = tokio::time::timeout(EXCHANGE_WAIT, waiting.child.wait()) => ended,
        () = cancelled.cancelled() => {
            kill(waiting).await;
            return Err("the sign-in was cancelled".to_owned());
        }
    };
    match ended {
        Ok(Ok(status)) if status.success() => {
            let _ = drain_output(&mut waiting.lines, &mut waiting.readers).await;
            tracing::info!(target: "codeg_lib::acp::antigravity_login", "[ACP][Antigravity] agy acp --login completed");
            Ok(())
        }
        Ok(Ok(status)) => {
            let output = drain_output(&mut waiting.lines, &mut waiting.readers).await;
            Err(summarise(&output, code)
                .unwrap_or_else(|| format!("agy acp --login exited with {status}")))
        }
        Ok(Err(error)) => {
            kill(waiting).await;
            Err(error.to_string())
        }
        Err(_) => {
            kill(waiting).await;
            Err("agy acp --login did not finish in time".to_owned())
        }
    }
}

/// `launch`'s own program and environment, as a session has them. An empty
/// value is a variable that is taken away (`acp::agent_process`): what Codeg
/// itself was started with doesn't reach `agy`.
fn login_command(launch: &ResolvedLaunch) -> tokio::process::Command {
    let runtime_env = launch_env_map(launch);
    let mut command = crate::process::tokio_command(&launch.program);
    command
        .arg("acp")
        .arg("--login")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for (key, value) in &antigravity_launch_env(&runtime_env) {
        if value.is_empty() {
            command.env_remove(key);
        } else {
            command.env(key, value);
        }
    }
    if let Some(dir) = antigravity_gemini_dir_arg(&runtime_env) {
        command.arg("--gemini-dir").arg(dir);
    }
    crate::appimage_env::restore_tokio(&mut command);
    command
}

fn spawn_login(launch: &ResolvedLaunch) -> Result<Waiting, AcpError> {
    tracing::info!(target: "codeg_lib::acp::antigravity_login",
        source = %launch.instance, "[ACP][Antigravity] starting agy acp --login");
    let mut child = login_command(launch)
        .spawn()
        .map_err(|error| AcpError::SpawnFailed(error.to_string()))?;
    let closed = |what: &str| AcpError::SpawnFailed(format!("agy acp --login closed {what}"));
    let stdin = child.stdin.take().ok_or_else(|| closed("stdin"))?;
    let stdout = child.stdout.take().ok_or_else(|| closed("stdout"))?;
    let stderr = child.stderr.take().ok_or_else(|| closed("stderr"))?;

    let (tx, lines) = mpsc::unbounded_channel();
    let stdout_reader = spawn_reader(stdout, tx.clone());
    let stderr_reader = spawn_reader(stderr, tx);
    Ok(Waiting {
        child,
        stdin: Some(stdin),
        lines,
        readers: [stdout_reader, stderr_reader],
    })
}

/// The CLI to ask beside a session (its usage): the very binary one would
/// launch.
///
/// There can be two copies: codeg downloads and pins the release
/// (`antigravity`), while the user's own install (`agy`) may sit on PATH or in
/// `%LOCALAPPDATA%\agy\bin`. [`crate::commands::acp::resolve_launchable_binary_for`]
/// applies the launch order (codeg's cache first, the user's install second)
/// and the launch's error handling, so whichever copy a session would actually
/// run answers — and it refuses exactly when a session would.
pub(crate) fn resolve_cli() -> Result<std::path::PathBuf, AcpError> {
    let meta = crate::acp::registry::get_agent_meta(AgentType::Antigravity);
    let cmd = match meta.distribution {
        crate::acp::registry::AgentDistribution::Binary { cmd, .. }
        | crate::acp::registry::AgentDistribution::System { cmd, .. } => cmd,
        _ => "agy",
    };
    crate::commands::acp::resolve_launchable_binary_for(AgentType::Antigravity, cmd)?.ok_or_else(
        || {
            AcpError::SdkNotInstalled(
                "Google Antigravity CLI is not installed. Please install it in Agent Settings."
                    .into(),
            )
        },
    )
}

/// A command of the CLI to run beside a session, in the environment a launch
/// with `runtime_env` hands it (credential policy included): it sees the
/// sign-in and the folder the sessions use. Only a tree `GEMINI_HOME` moved is
/// out of its reach: `acp` alone takes `--gemini-dir`.
pub(crate) fn cli_command(
    binary: &std::path::Path,
    runtime_env: &std::collections::BTreeMap<String, String>,
) -> tokio::process::Command {
    let mut command = crate::process::tokio_command(binary);
    for (key, value) in antigravity_launch_env(runtime_env) {
        if value.is_empty() {
            command.env_remove(&key);
        } else {
            command.env(&key, &value);
        }
    }
    command.env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
    crate::appimage_env::restore_tokio(&mut command);
    command
        .current_dir(std::env::temp_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    command
}

fn spawn_reader<R>(stream: R, tx: mpsc::UnboundedSender<String>) -> JoinHandle<()>
where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let mut lines = BufReader::new(stream).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            if tx.send(line).is_err() {
                break;
            }
        }
    })
}

/// 等待子进程退出后的 stdout/stderr 后台读取任务排空并收集全部剩余行，
/// 防止 `child.wait()` 返回后立刻 `try_recv()` 漏掉尾部报错信息。
async fn drain_output(
    lines: &mut mpsc::UnboundedReceiver<String>,
    readers: &mut [JoinHandle<()>; 2],
) -> Vec<String> {
    let deadline = tokio::time::Instant::now() + OUTPUT_DRAIN_WAIT;
    let mut output = Vec::new();
    loop {
        match tokio::time::timeout_at(deadline, lines.recv()).await {
            Ok(Some(line)) => output.push(line),
            Ok(None) => break,
            Err(_) => {
                for reader in readers.iter() {
                    reader.abort();
                }
                break;
            }
        }
    }
    output
}

async fn wait_for_url(lines: &mut mpsc::UnboundedReceiver<String>) -> Result<String, Refused> {
    let deadline = tokio::time::Instant::now() + URL_WAIT;
    let mut printed = Vec::new();
    loop {
        match tokio::time::timeout_at(deadline, lines.recv()).await {
            Err(_) => {
                return Err(Refused {
                    by_cli: false,
                    message: "agy acp --login did not print a sign-in link. Run `agy acp --login` in a terminal to see why.".to_owned(),
                })
            }
            // A refusal before the link (see "Personal accounts only" above)
            // says what to do; its last line is the message.
            Ok(None) => {
                return Err(Refused {
                    by_cli: true,
                    message: summarise(&printed, "").unwrap_or_else(|| {
                        "agy acp --login exited before printing a sign-in link".to_owned()
                    }),
                })
            }
            Ok(Some(line)) => {
                if let Some(url) = extract_url(&line) {
                    return Ok(url);
                }
                printed.push(line);
            }
        }
    }
}

/// 去除文本中的 ANSI CSI 转义序列，避免终端高亮包装影响 URL 提取。
fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for c in chars.by_ref() {
                if ('@'..='~').contains(&c) {
                    break;
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// 从 CLI 输出行中提取 OAuth 授权链接。
///
/// 仅匹配 Google 授权端点或带 `redirect_uri` / `client_id` 的 OAuth URL，
/// 避免把 CLI 启动日志或升级提示中的普通 `https://` 文档链接误识别为登录链接。
fn extract_url(line: &str) -> Option<String> {
    let cleaned = strip_ansi(line);
    cleaned
        .split_whitespace()
        .map(|token| {
            token
                .trim_start_matches(['(', '"', '\'', '<'])
                .trim_end_matches(['.', ',', ')', '"', '\'', '>'])
        })
        .find(|token| is_oauth_consent_url(token))
        .map(str::to_string)
}

fn is_oauth_consent_url(token: &str) -> bool {
    let Ok(parsed) = url::Url::parse(token) else {
        return false;
    };
    if parsed.scheme() != "https" {
        return false;
    }
    if parsed.host_str() == Some("accounts.google.com") {
        return true;
    }
    let has_redirect = parsed.query_pairs().any(|(k, _)| k == "redirect_uri");
    let has_client = parsed.query_pairs().any(|(k, _)| k == "client_id");
    has_redirect && has_client
}

async fn write_line(stdin: &mut ChildStdin, line: &str) -> Result<(), AcpError> {
    stdin
        .write_all(line.as_bytes())
        .await
        .map_err(|error| AcpError::protocol(format!("could not send the code to agy: {error}")))?;
    stdin
        .write_all(b"\n")
        .await
        .map_err(|error| AcpError::protocol(format!("could not send the code to agy: {error}")))?;
    stdin
        .flush()
        .await
        .map_err(|error| AcpError::protocol(format!("could not send the code to agy: {error}")))?;
    Ok(())
}

/// The last meaningful line the CLI printed, for a failed sign-in, with the
/// pasted secret / OAuth query parameters redacted.
fn summarise(lines: &[String], pasted: &str) -> Option<String> {
    let line = lines
        .iter()
        .rev()
        .map(|line| strip_ansi(line))
        .map(|line| line.trim().to_string())
        .find(|line| !line.is_empty())?;
    Some(redact_sensitive(&line, pasted))
}

fn redact_sensitive(message: &str, pasted: &str) -> String {
    let mut redacted = if !pasted.is_empty() {
        message.replace(pasted, "<redacted>")
    } else {
        message.to_string()
    };
    // 同时对可能由 URL 拆分出来的授权码做脱敏。
    if let Ok(parsed) = url::Url::parse(pasted) {
        for (k, v) in parsed.query_pairs() {
            if matches!(k.as_ref(), "code" | "token" | "access_token" | "refresh_token")
                && !v.is_empty()
            {
                redacted = redacted.replace(v.as_ref(), "<redacted>");
            }
        }
    }
    redacted
}

async fn kill(waiting: Waiting) {
    let Waiting {
        mut child,
        stdin,
        readers,
        ..
    } = waiting;
    drop(stdin);
    let _ = child.kill().await;
    let _ = child.wait().await;
    for reader in readers {
        reader.abort();
    }
}

#[cfg(test)]
mod tests {
    #[cfg(unix)]
    use std::path::Path;

    use super::*;

    #[test]
    fn extracts_the_consent_url_from_the_cli_output() {
        let line = "  https://accounts.google.com/o/oauth2/auth?x=1&y=2";
        assert_eq!(
            extract_url(line).as_deref(),
            Some("https://accounts.google.com/o/oauth2/auth?x=1&y=2")
        );
    }

    #[test]
    fn trims_trailing_prose_punctuation_and_ansi() {
        assert_eq!(
            extract_url("open \x1b[4mhttps://accounts.google.com/o?x=1\x1b[0m.").as_deref(),
            Some("https://accounts.google.com/o?x=1")
        );
    }

    #[test]
    fn ignores_non_oauth_urls_in_startup_prose() {
        assert_eq!(
            extract_url("Update available at https://antigravity.google/download."),
            None
        );
        assert_eq!(
            extract_url("https://auth.example.com/authorize?client_id=abc&redirect_uri=https%3A%2F%2Fexample.com").as_deref(),
            Some("https://auth.example.com/authorize?client_id=abc&redirect_uri=https%3A%2F%2Fexample.com")
        );
    }

    #[test]
    fn redacts_pasted_code_from_error_summary() {
        let lines = vec![
            "couldn't log in: invalid code 4/secret-auth-code".to_string(),
        ];
        assert_eq!(
            summarise(
                &lines,
                "https://antigravity.google/oauth-callback?code=4%2Fsecret-auth-code&state=1"
            )
            .as_deref(),
            Some("couldn't log in: invalid code <redacted>")
        );
    }

    /// With a unified sign-in stored, agy 1.5.29+ refuses before printing a
    /// link; the page gets the CLI's words, not a bare "exited".
    #[tokio::test]
    async fn a_refusal_before_the_link_reports_the_cli_words() {
        let (tx, mut lines) = mpsc::unbounded_channel();
        for line in [
            "",
            "unified Google session is active; run 'agy login' to sign in again",
            "",
        ] {
            tx.send(line.to_string()).unwrap();
        }
        drop(tx);
        let Err(refused) = wait_for_url(&mut lines).await else {
            panic!("there was no link");
        };
        assert!(refused.by_cli && asks_for_login(&refused.message), "{}", refused.message);
    }

    /// A stand-in for `agy`: it does `body` with its folder in `$dir`.
    #[cfg(unix)]
    fn agy(dir: &Path, instance: &str, home: Option<&Path>, body: &str) -> ResolvedLaunch {
        use std::collections::BTreeMap;

        let program = dir.join("agy");
        let script = format!("#!/bin/sh\ndir=\"$4\"\n{body}\n");
        crate::process::write_test_script(&program, &script);
        let text = |path: &Path| path.to_string_lossy().into_owned();
        let mut env_set = BTreeMap::from([("HOME".to_owned(), text(dir))]);
        env_set.insert(
            "GEMINI_HOME".to_owned(),
            home.map(text).unwrap_or_else(|| text(&dir.join(".gemini"))),
        );
        ResolvedLaunch {
            instance: instance.parse().unwrap(),
            program,
            args: Vec::new(),
            env_set,
            env_remove: Vec::new(),
            home: BTreeMap::new(),
            credential_binding: codeg_protocol::agent::CredentialBinding::new(instance),
            provider_binding: None,
        }
    }

    #[cfg(unix)]
    const TAKES_A_CODE: &str = r#"
        n=$(cat "$dir/n" 2>/dev/null || echo 0); echo $((n + 1)) > "$dir/n"
        echo "  https://accounts.google.com/o/oauth2/auth?n=$n"
        read -r code
        [ "$code" = good ] || { echo "couldn't log in: $code" >&2; exit 1; }
        mkdir -p "$dir/antigravity-cli"
        echo '{"token": {"refresh_token": "t"}, "id_token_email": "me@example.com"}' \
            > "$dir/antigravity-cli/antigravity-oauth-token""#;

    /// A child takes one code: after a refused one there is another link.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_refused_code_comes_with_a_new_link() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("work");
        std::fs::create_dir(&home).unwrap();
        let launch = agy(tmp.path(), "antigravity@work", Some(&home), TAKES_A_CODE);
        let link = |n: u32| SignInInteraction::PasteCode {
            url: format!("https://accounts.google.com/o/oauth2/auth?n={n}"),
        };
        let start = AntigravityLogin.begin(&launch, false).await.unwrap();
        assert_eq!(start.interaction, link(0));
        assert!(start.attempt.submit_code(" ").await.is_err());
        assert_eq!(start.attempt.renewed(), None, "the link was not used");

        let error = start.attempt.submit_code("bad").await.unwrap_err().to_string();
        assert_eq!(error, "couldn't log in: <redacted>");
        assert_eq!(start.attempt.renewed(), Some(link(1)));
        assert!(!start.attempt.stored());

        start.attempt.submit_code("good").await.unwrap();
        assert!(start.attempt.stored());
        start.attempt.wait().await.unwrap();
        assert!(home.join("antigravity-cli/antigravity-oauth-token").exists());
        assert!(start.attempt.submit_code("good").await.is_err());
    }

    /// `agy login`, which it asks for, signs in to `~/.gemini` whatever folder
    /// the source has: only there does the terminal go on with it.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_refusal_goes_on_in_the_terminal_only_in_the_usual_folder() {
        const REFUSES: &str = "echo \"unified Google session is active; run 'agy login'\"; exit 1";
        let tmp = tempfile::tempdir().unwrap();
        let moved = tmp.path().join("moved");
        let begin = |instance: &'static str, home: Option<&Path>| {
            let launch = agy(tmp.path(), instance, home, REFUSES);
            async move { AntigravityLogin.begin(&launch, false).await.err().unwrap() }
        };
        let usual = begin("antigravity", None).await;
        assert!(matches!(usual, DriverError::Unsupported { .. }), "{usual}");
        for instance in ["antigravity", "antigravity@work"] {
            let elsewhere = begin(instance, Some(&moved)).await;
            assert!(
                matches!(elsewhere, DriverError::SignIn { why: SignInFailure::OwnFolderOnly, .. }),
                "{instance}: {elsewhere}"
            );
        }
    }

    /// The copy a session runs has the distribution's own command name, not a
    /// hard-coded `agy`: the archive shipped by the pinned release is `antigravity`, and
    /// `resolve_launchable_binary_for` maps the system-install half back to
    /// `agy` itself.
    #[test]
    fn sign_in_resolves_the_managed_command_name() {
        let meta = crate::acp::registry::get_agent_meta(AgentType::Antigravity);
        let crate::acp::registry::AgentDistribution::Binary { cmd, .. } = meta.distribution else {
            panic!("Antigravity launches a codeg-managed binary now");
        };
        assert_eq!(cmd, "antigravity");
    }
}
