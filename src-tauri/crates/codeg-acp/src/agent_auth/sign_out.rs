//! Signing an account out: the kind's own command (the catalog's
//! `logout_args`), which also ends the login at the vendor's and empties a
//! keychain, and then the login files still in its home. A kind without a
//! command loses the files that hold nothing but its login
//! (`sign_out_files`); one whose files may hold more can't be signed out.

use std::process::Stdio;
use std::time::Duration;

use codeg_protocol::agent::ResolvedLaunch;

use super::terminal::login_instance_args;
use crate::agents::catalog::{self, AgentRecord};
use crate::agents::shadow_home;

/// How long the kind's command gets: it may ask the vendor to end the login.
const LIMIT: Duration = Duration::from_secs(30);

/// Whether Codeg can sign an account of `record`'s kind out.
pub(crate) fn supported(record: &AgentRecord) -> bool {
    !logout_args(record).is_empty() || files(record).next().is_some()
}

/// What goes from an account's home: never `secret_files` as such, where other
/// keys and settings of the user's may be.
fn files(record: &AgentRecord) -> impl Iterator<Item = &String> {
    record.login_files.iter().chain(&record.sign_out_files)
}

fn logout_args(record: &AgentRecord) -> &[String] {
    record
        .login
        .as_ref()
        .map(|login| login.logout_args.as_slice())
        .unwrap_or_default()
}

/// Sign the account of `launch` out. The files go even when the command
/// failed, whose failure is then the answer: a login it keeps elsewhere may
/// still be there.
pub(super) async fn sign_out(launch: &ResolvedLaunch) -> Result<(), String> {
    let kind = launch.instance.kind();
    let record = catalog::record(kind)
        .filter(|record| supported(record))
        .ok_or_else(|| format!("{kind} has no sign-out Codeg can run"))?;
    let asked = if logout_args(record).is_empty() {
        Ok(())
    } else {
        run_command(record, launch).await
    };
    if let Some(home) = catalog_home(record, launch).map(|home| record.sign_in_root(home)) {
        shadow_home::remove_login(home, files(record)).map_err(|err| err.to_string())?;
    }
    asked
}

/// The directory of the first home variable, where the agent's files are.
fn catalog_home<'a>(
    record: &AgentRecord,
    launch: &'a ResolvedLaunch,
) -> Option<&'a std::path::Path> {
    let var = record.home_vars.first()?.first()?;
    launch.home.get(var).map(std::path::PathBuf::as_path)
}

async fn run_command(record: &AgentRecord, launch: &ResolvedLaunch) -> Result<(), String> {
    let mut command = crate::process::tokio_command(&launch.program);
    command
        .args(logout_args(record))
        .args(login_instance_args(record, &launch.args));
    for name in &launch.env_remove {
        command.env_remove(name);
    }
    command
        .envs(&launch.env_set)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let shown = launch.program.display();
    match tokio::time::timeout(LIMIT, command.status()).await {
        Ok(Ok(status)) if status.success() => Ok(()),
        Ok(Ok(status)) => Err(format!("{shown} could not sign out ({status})")),
        Ok(Err(err)) => Err(format!("{shown} could not be run: {err}")),
        Err(_) => Err(format!("{shown} took too long to sign out")),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::{Path, PathBuf};

    use codeg_protocol::agent::{AgentInstanceId, CredentialBinding};

    use super::*;

    fn launch(instance: &str, home_var: &str, home: &Path, program: &Path) -> ResolvedLaunch {
        let instance: AgentInstanceId = instance.parse().unwrap();
        ResolvedLaunch {
            instance,
            program: program.to_path_buf(),
            args: Vec::new(),
            env_set: BTreeMap::from([(
                home_var.to_owned(),
                home.to_string_lossy().into_owned(),
            )]),
            env_remove: Vec::new(),
            home: BTreeMap::from([(
                home_var.to_owned(),
                // As the resolver has it.
                match home_var {
                    "GEMINI_CLI_HOME" => home.join(".gemini"),
                    _ => home.to_path_buf(),
                },
            )]),
            credential_binding: CredentialBinding::new("fixture"),
            provider_binding: None,
        }
    }

    /// Pi has no command for it: its login is the file.
    #[tokio::test]
    async fn a_kind_without_a_command_loses_its_login_file() {
        let home = tempfile::tempdir().unwrap();
        fs::write(home.path().join("auth.json"), "login").unwrap();
        fs::write(home.path().join("settings.json"), "{}").unwrap();
        let no_cli = PathBuf::from("/fixture/bin/pi");
        sign_out(&launch("pi@work", "PI_CODING_AGENT_DIR", home.path(), &no_cli))
            .await
            .expect("signed out");
        assert!(!home.path().join("auth.json").exists());
        assert!(home.path().join("settings.json").exists());
    }

    /// Its folder may be one the user chose: nothing else in there is touched.
    #[tokio::test]
    async fn only_the_files_that_are_nothing_but_a_login_go() {
        let home = tempfile::tempdir().unwrap();
        let folder = home.path().join(".gemini");
        fs::create_dir(&folder).unwrap();
        for file in ["oauth_creds.json", "settings.json", ".env"] {
            fs::write(folder.join(file), "{}").unwrap();
        }
        let no_cli = PathBuf::from("/fixture/bin/gemini");
        sign_out(&launch("gemini@work", "GEMINI_CLI_HOME", home.path(), &no_cli))
            .await
            .expect("signed out");
        assert!(!folder.join("oauth_creds.json").exists());
        assert!(folder.join("settings.json").exists() && folder.join(".env").exists());
    }

    #[cfg(unix)]
    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        crate::process::write_test_script(&path, &format!("#!/bin/sh\n{body}\n"));
        path
    }

    /// The command runs in the account's home; what it leaves goes too, also
    /// when it failed, and that it failed is said.
    #[cfg(unix)]
    #[tokio::test]
    async fn the_command_runs_under_the_accounts_launch() {
        let bin = tempfile::tempdir().unwrap();
        let home = tempfile::tempdir().unwrap();
        let login = home.path().join("auth.json");
        fs::write(&login, "login").unwrap();
        let willing = script(bin.path(), "codex", "echo \"$@\" > \"$CODEX_HOME/asked\"");
        sign_out(&launch("codex@work", "CODEX_HOME", home.path(), &willing))
            .await
            .expect("signed out");
        assert_eq!(
            fs::read_to_string(home.path().join("asked")).unwrap(),
            "logout\n"
        );
        assert!(!login.exists());

        fs::write(&login, "login").unwrap();
        let failing = script(bin.path(), "codex-failing", "exit 3");
        let error = sign_out(&launch("codex@work", "CODEX_HOME", home.path(), &failing))
            .await
            .unwrap_err();
        assert!(error.contains("could not sign out"), "{error}");
        assert!(!login.exists());
    }

    #[tokio::test]
    async fn a_kind_with_neither_says_so() {
        let home = tempfile::tempdir().unwrap();
        let keys = home.path().join(".env");
        fs::write(&keys, "KEY=1").unwrap();
        let no_cli = PathBuf::from("/fixture/bin/hermes");
        let error = sign_out(&launch("hermes@work", "HERMES_HOME", home.path(), &no_cli))
            .await
            .unwrap_err();
        assert!(error.contains("no sign-out"), "{error}");
        assert!(keys.exists());
    }
}
