//! What the user's login shell exports.
//!
//! An app started from the Dock or a desktop launcher gets the session's bare
//! environment: a short `PATH`, and none of the addresses and keys the user
//! exports in a shell profile. An agent's CLI in a terminal has them all, so
//! the shell is asked once, at startup, for `PATH` and for those names
//! ([`init`]).
//!
//! `PATH` becomes Codeg's own. The other values stay here ([`vars`]): in
//! Codeg's environment every program it starts would inherit them, the ones
//! that run on another account or key too.

use std::collections::BTreeMap;
use std::sync::OnceLock;

/// What an agent's CLI reads an address, a key, a region or a model from,
/// beside the names Codeg's agent records have ([`init`]'s `more`). A key
/// never comes without the names that say where it goes. Not the folders the
/// CLIs keep their files in: Codeg reads those files itself, and its own
/// environment says where they are.
pub const NAMES: &[&str] = &[
    // The clouds Claude Code runs on, and what they are reached with.
    "ANTHROPIC_AWS_API_KEY",
    "ANTHROPIC_AWS_BASE_URL",
    "ANTHROPIC_AWS_WORKSPACE_ID",
    "ANTHROPIC_BEDROCK_BASE_URL",
    "ANTHROPIC_BEDROCK_MANTLE_BASE_URL",
    "ANTHROPIC_BEDROCK_REGION_PREFIX",
    "ANTHROPIC_FOUNDRY_API_KEY",
    "ANTHROPIC_FOUNDRY_AUTH_TOKEN",
    "ANTHROPIC_FOUNDRY_BASE_URL",
    "ANTHROPIC_FOUNDRY_RESOURCE",
    "ANTHROPIC_GOOGLE_CLOUD_BASE_URL",
    "ANTHROPIC_GOOGLE_CLOUD_LOCATION",
    "ANTHROPIC_GOOGLE_CLOUD_PROJECT",
    "ANTHROPIC_GOOGLE_CLOUD_WORKSPACE_ID",
    "ANTHROPIC_SMALL_FAST_MODEL_AWS_REGION",
    "ANTHROPIC_VERTEX_BASE_URL",
    "ANTHROPIC_VERTEX_PROJECT_ID",
    "AWS_ACCESS_KEY_ID",
    "AWS_DEFAULT_REGION",
    "AWS_PROFILE",
    "AWS_REGION",
    "AWS_SECRET_ACCESS_KEY",
    "AWS_SESSION_TOKEN",
    "CLAUDE_CODE_SKIP_ANTHROPIC_AWS_AUTH",
    "CLAUDE_CODE_SKIP_ANTHROPIC_GOOGLE_CLOUD_AUTH",
    "CLAUDE_CODE_SKIP_BEDROCK_AUTH",
    "CLAUDE_CODE_SKIP_FOUNDRY_AUTH",
    "CLAUDE_CODE_SKIP_MANTLE_AUTH",
    "CLAUDE_CODE_SKIP_VERTEX_AUTH",
    "CLOUD_ML_REGION",
    // Google's, for Gemini CLI, Antigravity, OpenCode and Pi.
    "GCLOUD_PROJECT",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "GOOGLE_CLOUD_LOCATION",
    "GOOGLE_CLOUD_PROJECT",
    "GOOGLE_GENERATIVE_AI_API_KEY",
    "GOOGLE_VERTEX_BASE_URL",
    "GOOGLE_VERTEX_LOCATION",
    "GOOGLE_VERTEX_PROJECT",
    // What goes with the key of one agent: the provider it is for, headers,
    // models.
    "CLINE_PROVIDER",
    "CODEBUDDY_BIG_SLOW_MODEL",
    "CODEBUDDY_CODE_SUBAGENT_MODEL",
    "CODEBUDDY_CUSTOM_HEADERS",
    "CODEBUDDY_MODEL",
    "CODEBUDDY_SMALL_FAST_MODEL",
    "DEEPSEEK_ACP_PROVIDER",
    "KIMI_CODE_CUSTOM_HEADERS",
    "KIMI_MODEL_CAPABILITIES",
    "KIMI_MODEL_MAX_CONTEXT_SIZE",
    "KIMI_MODEL_PROVIDER_TYPE",
    // Providers OpenCode and Pi reach with a key from the environment.
    "AZURE_OPENAI_API_VERSION",
    "AZURE_OPENAI_DEPLOYMENT_NAME_MAP",
    "CLOUDFLARE_ACCOUNT_ID",
    "ZHIPU_API_KEY",
];

static VARS: OnceLock<BTreeMap<String, String>> = OnceLock::new();

/// Take `PATH` from the login shell, and remember what it exports of
/// [`NAMES`] and of `more`: the names Codeg's agent records have, and the ones
/// a CLI's settings read a key from. Waits for the shell at most five seconds;
/// without an answer everything stays as it was.
///
/// Call once at startup, before any other thread runs, like the other changes
/// to `PATH` (`process::ensure_node_in_path`): it changes the process
/// environment. Does nothing on Windows, where a started app has the user's
/// variables.
pub fn init(more: &[String]) {
    start(true, more);
}

/// [`init`] for a program whose `PATH` is right as it is, a server's: the
/// profile of a container or a service account would replace the one its image
/// or its unit sets.
pub fn init_keep_path(more: &[String]) {
    start(false, more);
}

/// What the login shell exported of the names it was asked for that Codeg's
/// own process doesn't have. Never put into Codeg's environment. Empty until
/// [`init`].
pub fn vars() -> &'static BTreeMap<String, String> {
    static NONE: BTreeMap<String, String> = BTreeMap::new();
    VARS.get().unwrap_or(&NONE)
}

/// Windows has no login shell.
#[cfg(not(unix))]
pub fn path() -> Option<String> {
    None
}

/// The login shell's `PATH` as it is now: what the user installed since the
/// start may have added to it. Waits for the shell at most five seconds.
/// `None` without an answer.
#[cfg(unix)]
pub fn path() -> Option<String> {
    let command = crate::process::std_command(shell());
    match unix::ask_by(command, &[PATH], dirs::home_dir().as_deref(), unix::LIMIT) {
        Ok(mut found) => found.remove(PATH).filter(|path| !path.is_empty()),
        Err(error) => {
            tracing::warn!(
                target: "codeg_lib::login_shell",
                "[PATH] reading the login shell's PATH failed: {error}"
            );
            None
        }
    }
}

/// The user's shell.
#[cfg(unix)]
fn shell() -> std::ffi::OsString {
    std::env::var_os("SHELL")
        .filter(|shell| !shell.is_empty())
        .unwrap_or_else(|| unix::DEFAULT_SHELL.into())
}

#[cfg(not(unix))]
fn start(_set_path: bool, _more: &[String]) {}

#[cfg(unix)]
fn start(set_path: bool, more: &[String]) {
    let shell = shell();
    let mut names = vec![PATH];
    names.extend_from_slice(NAMES);
    names.extend(
        more.iter()
            .map(String::as_str)
            .filter(|name| is_name(name) && !NAMES.contains(name) && *name != PATH),
    );
    let mut found = match unix::ask(&shell, &names, dirs::home_dir().as_deref(), unix::LIMIT) {
        Ok(found) => found,
        Err(error) => {
            tracing::error!(
                target: "codeg_lib::login_shell",
                "[PATH] reading the login shell's environment failed: {error}"
            );
            return;
        }
    };
    let path = found.remove(PATH).filter(|path| !path.is_empty());
    if let Some(path) = path.filter(|_| set_path) {
        std::env::set_var(PATH, path);
    }
    // An empty one says "not set" to every CLI that reads it.
    found.retain(|name, value| !value.is_empty() && std::env::var_os(name).is_none());
    let _ = VARS.set(found);
}

#[cfg(unix)]
const PATH: &str = "PATH";

/// Whether `name` can stand in the script as a variable.
#[cfg(unix)]
fn is_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(unix)]
mod unix {
    use std::collections::hash_map::RandomState;
    use std::collections::BTreeMap;
    use std::ffi::OsStr;
    use std::hash::{BuildHasher, Hasher};
    use std::io::{self, Read};
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    use std::path::Path;
    use std::process::{Child, ChildStdout, Command, Stdio};
    use std::time::{Duration, Instant};

    pub(super) const DEFAULT_SHELL: &str = if cfg!(target_os = "macos") {
        "/bin/zsh"
    } else {
        "/bin/sh"
    };

    /// How long the user's profile may take. Codeg's window waits for it.
    pub(super) const LIMIT: Duration = Duration::from_secs(5);

    #[derive(Debug)]
    pub(super) enum ShellError {
        Spawn(io::Error),
        Read(io::Error),
        /// The shell ended, or closed its output, without an answer.
        NoAnswer,
        TimedOut(Duration),
    }

    impl std::fmt::Display for ShellError {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            match self {
                Self::Spawn(error) => write!(f, "could not start the shell: {error}"),
                Self::Read(error) => write!(f, "could not read from the shell: {error}"),
                Self::NoAnswer => write!(f, "the shell ended without an answer"),
                Self::TimedOut(limit) => {
                    write!(f, "the shell gave no answer in {} s", limit.as_secs_f32())
                }
            }
        }
    }

    /// The values `shell`, as an interactive login shell, exports of `names`.
    /// One it doesn't export is absent.
    ///
    /// The output is read up to a mark and not to its end: a job the profile
    /// starts in the background keeps it open.
    pub(super) fn ask(
        shell: &OsStr,
        names: &[&str],
        home: Option<&Path>,
        limit: Duration,
    ) -> Result<BTreeMap<String, String>, ShellError> {
        ask_by(Command::new(shell), names, home, limit)
    }

    /// [`ask`], the shell started by `command`.
    pub(super) fn ask_by(
        mut command: Command,
        names: &[&str],
        home: Option<&Path>,
        limit: Duration,
    ) -> Result<BTreeMap<String, String>, ShellError> {
        let deadline = Instant::now() + limit;
        let mark = mark();
        let end = format!("{mark}{mark}");
        let flags = flags(command.get_program());
        command
            .args([flags, script(names, &mark).as_str()])
            // Oh My Zsh would ask whether to update, and wait.
            .env("DISABLE_AUTO_UPDATE", "true")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        if let Some(home) = home {
            command.current_dir(home);
        }
        // A session of its own: a profile that reads from the terminal gets
        // nothing, and the interactive shell doesn't take the terminal Codeg
        // may have been started from.
        // SAFETY: `setsid` is async-signal-safe and touches no memory.
        unsafe {
            command.pre_exec(|| {
                libc::setsid();
                Ok(())
            });
        }
        let mut child = command.spawn().map_err(ShellError::Spawn)?;
        let Some(mut stdout) = child.stdout.take() else {
            stop(&mut child);
            return Err(ShellError::NoAnswer);
        };
        match read_until(&mut stdout, end.as_bytes(), deadline, limit) {
            Ok(output) => {
                // What still runs of the profile (an ssh-agent) is the user's.
                let _ = child.wait();
                Ok(parse(&String::from_utf8_lossy(&output), &mark, names))
            }
            Err(error) => {
                stop(&mut child);
                Err(error)
            }
        }
    }

    /// Something no profile prints.
    fn mark() -> String {
        format!("_CG{:016x}_", RandomState::new().build_hasher().finish())
    }

    /// csh and tcsh take `-l` only as their one argument.
    fn flags(shell: &OsStr) -> &'static str {
        match Path::new(shell).file_name().and_then(OsStr::to_str) {
            Some("csh" | "tcsh") => "-ic",
            _ => "-ilc",
        }
    }

    /// Prints `mark`, `NAME=value` and `mark` for each exported name, `mark`
    /// twice. One single-quoted word without a quote or a line break in it, so
    /// every shell hands the same text to `/bin/sh`; `exec` leaves no login
    /// shell behind whose logout file could add to the output.
    fn script(names: &[&str], mark: &str) -> String {
        let names = names.join(" ");
        format!(
            "exec /bin/sh -c 'printf \"%s\" {mark}; for n in {names}; do \
             eval \"test -n \\\"\\${{$n+x}}\\\" && printf \\\"%s=%s\\\" $n \\\"\\$$n\\\" \
             && printf {mark}\"; done; printf \"%s\" {mark}{mark}'"
        )
    }

    /// Everything up to and with the first `end`.
    fn read_until(
        stdout: &mut ChildStdout,
        end: &[u8],
        deadline: Instant,
        limit: Duration,
    ) -> Result<Vec<u8>, ShellError> {
        let mut output = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(ShellError::TimedOut(limit));
            }
            let mut ready = libc::pollfd {
                fd: stdout.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            // SAFETY: one valid `pollfd` for a descriptor `stdout` keeps open.
            let count = unsafe { libc::poll(&mut ready, 1, left.as_millis().max(1) as i32) };
            if count < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return Err(ShellError::Read(error));
            }
            if count == 0 {
                continue;
            }
            let read = match stdout.read(&mut chunk) {
                Ok(0) => return Err(ShellError::NoAnswer),
                Ok(read) => read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(ShellError::Read(error)),
            };
            // The end may have come in two parts.
            let from = output.len().saturating_sub(end.len());
            output.extend_from_slice(&chunk[..read]);
            if output[from..].windows(end.len()).any(|part| part == end) {
                return Ok(output);
            }
        }
    }

    /// End the shell and what it started.
    fn stop(child: &mut Child) {
        // SAFETY: the child leads its own process group (`setsid`); it was not
        // waited for yet, so the id is still its.
        unsafe {
            libc::kill(-(child.id() as i32), libc::SIGKILL);
        }
        let _ = child.kill();
        let _ = child.wait();
    }

    fn parse(output: &str, mark: &str, names: &[&str]) -> BTreeMap<String, String> {
        let answer = output
            .split_once(mark)
            .and_then(|(_, rest)| rest.split_once(&format!("{mark}{mark}")))
            .map_or("", |(answer, _)| answer);
        answer
            .split(mark)
            .filter_map(|part| part.split_once('='))
            .filter(|(name, _)| names.contains(name))
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::path::PathBuf;

        const TIME: Duration = Duration::from_secs(20);

        /// A stand-in for the user's shell: runs `profile`, then the command
        /// it was given, as a login shell does.
        fn shell(dir: &Path, name: &str, profile: &str) -> PathBuf {
            let path = dir.join(name);
            crate::process::write_test_script(
                &path,
                &format!("#!/bin/sh\nprintf '%s' \"$1\" > \"$0.flags\"\n{profile}\neval \"$2\"\n"),
            );
            path
        }

        fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
            pairs
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect()
        }

        #[test]
        fn what_the_profile_exports_comes_back_exact() {
            let dir = tempfile::tempdir().unwrap();
            let shell = shell(
                dir.path(),
                "zsh",
                "export CG_PLAIN=sk-test-1\n\
                 export CG_ODD='a \"b\" $HOME `id` \\ 'é'\n\nlast'\n\
                 export CG_EMPTY=\n\
                 CG_NOT_EXPORTED=no\n\
                 export CG_OTHER=never-asked-for",
            );
            let found = ask(
                shell.as_os_str(),
                &["CG_PLAIN", "CG_ODD", "CG_EMPTY", "CG_NOT_EXPORTED", "CG_UNSET"],
                Some(dir.path()),
                TIME,
            )
            .unwrap();
            assert_eq!(
                found,
                map(&[
                    ("CG_PLAIN", "sk-test-1"),
                    ("CG_ODD", "a \"b\" $HOME `id` \\ é\n\nlast"),
                    ("CG_EMPTY", ""),
                ])
            );
            assert_eq!(
                std::fs::read_to_string(dir.path().join("zsh.flags")).unwrap(),
                "-ilc"
            );
        }

        #[test]
        fn noise_and_a_job_left_running_change_nothing() {
            let dir = tempfile::tempdir().unwrap();
            let shell = shell(
                dir.path(),
                "bash",
                "echo 'Welcome! CG_KEY=wrong'\n\
                 printf '\\033[1mbold\\033[0m _CG'\n\
                 read answer\n\
                 sleep 30 &\n\
                 trap 'echo CG_KEY=bye' EXIT\n\
                 export CG_KEY=right",
            );
            let started = Instant::now();
            let found = ask(shell.as_os_str(), &["CG_KEY"], Some(dir.path()), TIME).unwrap();
            assert_eq!(found, map(&[("CG_KEY", "right")]));
            assert!(started.elapsed() < TIME);
        }

        /// In the group of whoever started it, an interactive shell that isn't
        /// the terminal's foreground job would have the system stop them all.
        #[test]
        fn the_shell_has_a_session_of_its_own() {
            let dir = tempfile::tempdir().unwrap();
            let shell = shell(
                dir.path(),
                "zsh",
                "export CG_SELF=$$\n\
                 export CG_GROUP=$(ps -o pgid= -p $$ | tr -d ' ')",
            );
            let names = ["CG_SELF", "CG_GROUP"];
            let found = ask(shell.as_os_str(), &names, Some(dir.path()), TIME).unwrap();
            assert!(!found["CG_SELF"].is_empty());
            assert_eq!(found["CG_GROUP"], found["CG_SELF"]);
        }

        #[test]
        fn the_path_is_the_one_the_profile_leaves() {
            let dir = tempfile::tempdir().unwrap();
            let profile = "echo PATH=/wrong\nexport PATH=/cg/one:/usr/bin:/bin";
            let shell = shell(dir.path(), "bash", profile);
            let path = temp_env::with_var("SHELL", Some(&shell), super::super::path);
            assert_eq!(path.as_deref(), Some("/cg/one:/usr/bin:/bin"));
        }

        #[test]
        fn a_profile_that_hangs_is_given_up() {
            let dir = tempfile::tempdir().unwrap();
            let shell = shell(dir.path(), "zsh", "sleep 60");
            let started = Instant::now();
            let error = ask(
                shell.as_os_str(),
                &["CG_KEY"],
                Some(dir.path()),
                Duration::from_millis(300),
            )
            .unwrap_err();
            assert!(matches!(error, ShellError::TimedOut(_)), "{error}");
            assert!(started.elapsed() < Duration::from_secs(30));
        }

        #[test]
        fn a_profile_that_ends_the_shell_gives_no_answer() {
            let dir = tempfile::tempdir().unwrap();
            let shell = shell(dir.path(), "zsh", "exit 3");
            let error = ask(shell.as_os_str(), &["CG_KEY"], Some(dir.path()), TIME).unwrap_err();
            assert!(matches!(error, ShellError::NoAnswer), "{error}");

            let missing = dir.path().join("no-such-shell");
            let error = ask(missing.as_os_str(), &["CG_KEY"], None, TIME).unwrap_err();
            assert!(matches!(error, ShellError::Spawn(_)), "{error}");
        }

        #[test]
        fn csh_gets_no_login_flag() {
            assert_eq!(flags(OsStr::new("/bin/tcsh")), "-ic");
            assert_eq!(flags(OsStr::new("csh")), "-ic");
            assert_eq!(flags(OsStr::new("/usr/local/bin/fish")), "-ilc");
        }

        #[test]
        fn marks_differ_and_need_no_quoting() {
            let one = mark();
            assert_ne!(one, mark());
            assert!(super::super::is_name(&one));
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn every_name_can_stand_in_the_script() {
        let mut seen = std::collections::BTreeSet::new();
        for name in NAMES {
            assert!(is_name(name), "{name}");
            assert!(seen.insert(name), "{name} is there twice");
        }
        for name in ["", "1KEY", "MY-KEY", "KEY;id", "KEY NAME", "$KEY"] {
            assert!(!is_name(name), "{name}");
        }
    }
}
