//! Whether a program that isn't Codeg's has a session open: a CLI that outlived
//! the Codeg it ran under, and finishes the turn a crash cut off, or the user's
//! own in a terminal. Either was started with the session's id. Not on Windows,
//! which ends what Codeg runs together with it.

use std::collections::HashMap;
use std::io;

struct Process {
    parent: u32,
    command: String,
}

/// Whether a program beside this Codeg and what it runs names `session`.
pub(super) async fn is_open(session: &str) -> io::Result<bool> {
    let session = session.to_owned();
    let look = move || running().map(|all| is_named(&all, &session, std::process::id()));
    let looked = tokio::task::spawn_blocking(look).await;
    looked.unwrap_or_else(|error| Err(io::Error::other(error)))
}

fn is_named(running: &HashMap<u32, Process>, session: &str, own: u32) -> bool {
    let mut named = running
        .iter()
        .filter(|(_, process)| process.command.contains(session));
    named.any(|(pid, _)| !is_under(running, *pid, own))
}

/// Whether `pid` is `own`, or was started by it or by one that was.
fn is_under(running: &HashMap<u32, Process>, mut pid: u32, own: u32) -> bool {
    // At most as many steps as there are processes: an id given anew while they
    // were listed could lead in a circle.
    for _ in 0..=running.len() {
        if pid == own {
            return true;
        }
        let Some(process) = running.get(&pid) else {
            return false;
        };
        pid = process.parent;
    }
    false
}

#[cfg(target_os = "linux")]
fn running() -> io::Result<HashMap<u32, Process>> {
    let mut running = HashMap::new();
    for entry in std::fs::read_dir("/proc")? {
        let entry = entry?;
        let Some(pid) = entry.file_name().to_str().and_then(|name| name.parse().ok()) else {
            continue;
        };
        // One that has ended since has neither.
        let Ok(stat) = std::fs::read_to_string(entry.path().join("stat")) else {
            continue;
        };
        let Ok(command) = std::fs::read(entry.path().join("cmdline")) else {
            continue;
        };
        // `<pid> (<name>) <state> <parent> …`, and the name may hold anything.
        let after_name = stat.rsplit(')').next().unwrap_or_default();
        let Some(parent) = after_name.split_whitespace().nth(1) else {
            continue;
        };
        let process = Process {
            parent: parent.parse().unwrap_or_default(),
            command: String::from_utf8_lossy(&command).into_owned(),
        };
        running.insert(pid, process);
    }
    Ok(running)
}

#[cfg(not(target_os = "linux"))]
fn running() -> io::Result<HashMap<u32, Process>> {
    let listed = crate::process::std_command("/bin/ps")
        .args(["-axww", "-o", "pid=,ppid=,command="])
        .output()?;
    if !listed.status.success() {
        return Err(io::Error::other(format!("ps ended with {}", listed.status)));
    }
    let listed = String::from_utf8_lossy(&listed.stdout);
    let line = |line: &str| {
        let (pid, rest) = line.trim_start().split_once(' ')?;
        let (parent, command) = rest.trim_start().split_once(' ')?;
        let process = Process {
            parent: parent.parse().ok()?,
            command: command.to_owned(),
        };
        Some((pid.parse().ok()?, process))
    };
    Ok(listed.lines().filter_map(line).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = "5d0f4c1e-0000-4000-8000-0000000000e1";

    #[test]
    fn what_codeg_runs_itself_is_not_somebody_elses() {
        let cli = format!("claude --resume {SESSION} --verbose");
        let running = |under: u32| {
            [
                (1, 0, "init"),
                (50, 1, "codeg-server"),
                // An npm launcher between the two.
                (51, 50, "node"),
                (60, 1, "zsh"),
                (70, under, cli.as_str()),
            ]
            .into_iter()
            .map(|(pid, parent, command)| {
                let command = command.to_owned();
                (pid, Process { parent, command })
            })
            .collect::<HashMap<_, _>>()
        };
        for (under, elsewhere) in [(50, false), (51, false), (60, true), (1, true)] {
            assert_eq!(is_named(&running(under), SESSION, 50), elsewhere, "{under}");
        }
        assert!(!is_named(&running(1), "5d0f4c1e-0000-4000-8000-0000000000e2", 50));
        // It lists itself as its own parent's parent.
        assert!(is_named(&running(70), SESSION, 50));
    }

    /// A shell that is there for a while, started with `session` after its script,
    /// and once that has printed something: on Linux a program just started is
    /// listed with the command of the one that started it for a moment.
    fn start(script: &str, session: &str) -> std::process::Child {
        let mut child = crate::process::std_command("/bin/sh")
            .args(["-c", script, session])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let printed = child.stdout.as_mut().unwrap();
        std::io::Read::read_exact(printed, &mut [0]).unwrap();
        child
    }

    #[tokio::test]
    async fn a_program_of_codegs_is_told_from_one_that_outlived_its_own() {
        let session = uuid::Uuid::new_v4().to_string();
        // It waits for its input to end.
        let mut ours = start("echo; read -r line; exit 0", &session);
        let seen = running().unwrap();
        let elsewhere = is_open(&session).await.unwrap();
        ours.kill().unwrap();
        ours.wait().unwrap();
        let process = &seen[&ours.id()];
        assert!(process.command.contains(&session), "{}", process.command);
        assert_eq!(process.parent, std::process::id());
        assert!(!elsewhere);

        // It starts another and is gone.
        let session = uuid::Uuid::new_v4().to_string();
        let script = r#"/bin/sh -c "echo; sleep 3; exit 0" "$0" &"#;
        start(script, &session).wait().unwrap();
        assert!(is_open(&session).await.unwrap());
        assert!(!is_open(&uuid::Uuid::new_v4().to_string()).await.unwrap());
    }
}
