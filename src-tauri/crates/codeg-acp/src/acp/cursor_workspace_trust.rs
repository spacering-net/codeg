//! Cursor's workspace trust gate.
//!
//! From 2026.12.14-b001b4d, `cursor-agent acp` (signed in) refuses to open a
//! session — `session/new` and `session/load` alike — in a folder Cursor does
//! not trust (`./src/acp/workspace-trust.ts`):
//!
//! ```text
//! {code: -32600, message: "Invalid request: Workspace Trust Required: <path>
//!  is not trusted. Run 'agent' in this folder interactively to decide, or
//!  start the ACP server with --trust, --yolo, or -f if you trust it.",
//!  data: {workspacePath: "<path>"}}
//! ```
//!
//! where `<path>` is the real path of the session's `cwd`. A folder is trusted
//! when it, or a parent other than the home folder, carries Cursor's trust
//! marker, or when the process was started with `--trust`, `--force` or
//! `--yolo` and the session lies inside the folder it was started in.
//!
//! codeg never trusts a folder on the user's behalf (trusting lets the folder's
//! own `.cursor` configuration load), so it does not pass `--trust`, and passes
//! `--force` only for Run Everything, which the user chose. The refusal reaches
//! the user as `cursor_workspace_trust_required`, and only their explicit
//! "Trust folder" writes the marker, exactly as Cursor's interactive prompt does
//! (`./src/workspace/approval.tsx`, `C` in the bundle):
//!
//! ```text
//! <projects>/<slug>/.workspace-trusted
//! {
//!   "trustedAt": "<new Date().toISOString()>",
//!   "workspacePath": "<path>"
//! }
//! ```
//!
//! (`--trust` writes the same file with `"trustMethod": "cli-flag"`, and a
//! worktree inheriting trust `"inherited"`; Cursor reads none of it back, only
//! whether the file exists.) `<projects>` is `$CURSOR_DATA_DIR/projects`, else
//! `~/.cursor/projects` — `CURSOR_CONFIG_DIR` does not move it
//! (`cursor-config/dist/paths.js`, `m4`) — and `<slug>` is
//! [`project_slug`] of the path.

use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use chrono::{SecondsFormat, Utc};
use serde::Serialize;

use crate::acp::error::AcpError;
use crate::parsers::AgentEnv;

/// The marker file Cursor looks for in a folder's project directory.
pub const TRUST_MARKER_FILE: &str = ".workspace-trusted";

/// The words Cursor's refusal carries; with `-32600` and `data.workspacePath`
/// they are what tells it from any other invalid request.
const TRUST_REQUIRED_TEXT: &str = "Workspace Trust Required";

/// The folder Cursor's trust gate refused to open a session in, or `None` when
/// `err` is not that refusal.
pub fn untrusted_workspace(err: &agent_client_protocol::Error) -> Option<String> {
    if !matches!(
        err.code,
        agent_client_protocol::schema::v1::ErrorCode::InvalidRequest
    ) || !err.message.contains(TRUST_REQUIRED_TEXT)
    {
        return None;
    }
    err.data
        .as_ref()?
        .get("workspacePath")?
        .as_str()
        .filter(|path| !path.is_empty())
        .map(str::to_string)
}

/// Cursor's project directory name for a path (`utils/dist/workspace-paths.js`,
/// `r_`): every character but an ASCII letter or digit becomes `-`, runs of
/// `-` collapse to one, and leading and trailing `-` go.
///
/// JavaScript replaces UTF-16 code units, so a character outside the BMP
/// becomes two dashes there and one here; the collapse makes them the same.
pub fn project_slug(path: &str) -> String {
    let mut slug = String::with_capacity(path.len());
    for ch in path.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch);
        } else if !slug.is_empty() && !slug.ends_with('-') {
            slug.push('-');
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    slug
}

/// Where Cursor launched with `env` keeps its per-folder project directories.
/// `workspace` is the folder it is launched in, which a relative
/// `CURSOR_DATA_DIR` is resolved against, as it is by the CLI.
///
/// The home it falls back to is the CHILD's: a `HOME` (`USERPROFILE` on
/// Windows) set in the agent's environment is what the CLI's `homedir()`
/// answers, so the marker has to land in that profile, not codeg's. Node
/// hands a relative one back as is, so it too is resolved in the folder the
/// CLI runs in.
pub fn projects_dir_for_env(env: &AgentEnv, workspace: &Path) -> Option<PathBuf> {
    #[cfg(windows)]
    const HOME_KEY: &str = "USERPROFILE";
    #[cfg(not(windows))]
    const HOME_KEY: &str = "HOME";
    let home = env
        .var_os(HOME_KEY)
        .filter(|value| !value.is_empty())
        .map(|home| workspace.join(PathBuf::from(home)))
        .or_else(dirs::home_dir);
    projects_dir_from(env.var_os("CURSOR_DATA_DIR"), home, workspace)
}

fn projects_dir_from(
    data_dir: Option<OsString>,
    home: Option<PathBuf>,
    workspace: &Path,
) -> Option<PathBuf> {
    // `t?.trim() ? t : join(homedir(), ".cursor")`: a blank value counts as
    // unset, any other is used as given.
    let data_dir = match data_dir.filter(|value| !value.to_string_lossy().trim().is_empty()) {
        Some(dir) => workspace.join(PathBuf::from(dir)),
        None => home?.join(".cursor"),
    };
    Some(data_dir.join("projects"))
}

/// The marker's content, field for field as the interactive prompt writes it.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct TrustMarker<'a> {
    trusted_at: String,
    workspace_path: &'a str,
}

/// Trust `workspace` for Cursor: write its marker under `projects_dir`.
///
/// `workspace` must be an absolute path to an existing directory. The marker
/// is keyed by the path exactly as given, because Cursor keys its check by
/// the exact text of the session folder's real path (`realpathSync` under
/// Node): pass the path Cursor named in its refusal (`data.workspacePath`).
/// Resolving it again here could spell it differently (a Windows drive
/// letter's case, say) and land the marker under another slug. A marker
/// already there is left alone — it may be a decision the user made in a
/// terminal. Returns the path that is now trusted.
pub fn trust_workspace_at(projects_dir: &Path, workspace: &Path) -> Result<String, AcpError> {
    if !workspace.is_absolute() {
        return Err(AcpError::protocol(format!(
            "cannot trust {}: not an absolute path",
            workspace.display()
        )));
    }
    if !workspace.is_dir() {
        return Err(AcpError::protocol(format!(
            "cannot trust {}: not an existing folder",
            workspace.display()
        )));
    }
    let real_text = workspace.to_string_lossy().into_owned();
    let slug = project_slug(&real_text);
    if slug.is_empty() {
        return Err(AcpError::protocol(format!(
            "cannot trust {real_text}: Cursor has no project folder for it"
        )));
    }
    // The slug is ASCII letters, digits and single dashes, so it can neither
    // climb out of `projects_dir` nor name a nested path — but an existing
    // `<slug>` symlink still could, and `create_dir_all` follows it. The
    // projects dir itself may be a link (a relocated `~/.cursor`); the
    // project dir must resolve to a child of wherever that leads.
    let project_dir = projects_dir.join(&slug);
    fs::create_dir_all(&project_dir)
        .map_err(|e| AcpError::protocol(format!("create {} failed: {e}", project_dir.display())))?;
    let contained = match (
        fs::canonicalize(projects_dir),
        fs::canonicalize(&project_dir),
    ) {
        (Ok(root), Ok(dir)) => dir.parent() == Some(root.as_path()),
        _ => false,
    };
    if !contained {
        return Err(AcpError::protocol(format!(
            "cannot trust {real_text}: {} does not resolve inside {}",
            project_dir.display(),
            projects_dir.display()
        )));
    }
    let marker = project_dir.join(TRUST_MARKER_FILE);
    let content = serde_json::to_string_pretty(&TrustMarker {
        trusted_at: Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true),
        workspace_path: &real_text,
    })
    .map_err(|e| AcpError::protocol(format!("encode trust marker failed: {e}")))?;
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&marker)
    {
        Ok(mut file) => file
            .write_all(content.as_bytes())
            .map_err(|e| AcpError::protocol(format!("write {} failed: {e}", marker.display())))?,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => {
            return Err(AcpError::protocol(format!(
                "write {} failed: {e}",
                marker.display()
            )))
        }
    }
    tracing::info!(target: "codeg_lib::acp::cursor_workspace_trust", "[ACP][Cursor] trusted {real_text} ({})", marker.display());
    Ok(real_text)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Cursor's refusal as b001b4d's own trust module throws it (loaded under
    /// the bundled Node with an isolated home), as it reaches codeg.
    fn trust_refusal(path: &str) -> agent_client_protocol::Error {
        agent_client_protocol::Error::new(
            -32600,
            format!(
                "Invalid request: Workspace Trust Required: {path} is not trusted. \
                 Run 'agent' in this folder interactively to decide, or start the \
                 ACP server with --trust, --yolo, or -f if you trust it."
            ),
        )
        .data(serde_json::json!({ "workspacePath": path }))
    }

    #[test]
    fn the_refusal_names_its_folder() {
        let path = "/Users/me/work/proj";
        assert_eq!(
            untrusted_workspace(&trust_refusal(path)).as_deref(),
            Some(path)
        );
        // A path that itself reads like the message is still taken from `data`.
        let odd = r"C:\Users\me\Workspace Trust Required: x";
        assert_eq!(
            untrusted_workspace(&trust_refusal(odd)).as_deref(),
            Some(odd)
        );
    }

    #[test]
    fn other_invalid_requests_are_not_the_refusal() {
        let mut no_data = trust_refusal("/p");
        no_data.data = None;
        assert_eq!(untrusted_workspace(&no_data), None);

        let mut empty = trust_refusal("/p");
        empty.data = Some(serde_json::json!({ "workspacePath": "" }));
        assert_eq!(untrusted_workspace(&empty), None);

        let other = agent_client_protocol::Error::new(-32600, "Invalid request: bad cwd")
            .data(serde_json::json!({ "workspacePath": "/p" }));
        assert_eq!(untrusted_workspace(&other), None);

        let mut internal = trust_refusal("/p");
        internal.code = agent_client_protocol::schema::v1::ErrorCode::InternalError;
        assert_eq!(untrusted_workspace(&internal), None);
    }

    /// Every case as b001b4d's own `r_` answers it, run under its bundled
    /// Node 26.15.0 (darwin/arm64 archive).
    #[test]
    fn the_slug_is_cursors() {
        for (path, slug) in [
            ("/Users/alice/work/my-app", "Users-alice-work-my-app"),
            (
                "/Users/alice/work/my app (copy)",
                "Users-alice-work-my-app-copy",
            ),
            (
                "/Users/alice/work/--weird__name--/",
                "Users-alice-work-weird-name",
            ),
            ("/tmp/proj.v2", "tmp-proj-v2"),
            (
                "/private/var/folders/x/T/中文项目",
                "private-var-folders-x-T",
            ),
            ("/home/bob/emoji-😀-dir", "home-bob-emoji-dir"),
            (r"C:\Users\bob\src\app", "C-Users-bob-src-app"),
            (r"\\server\share\repo", "server-share-repo"),
            ("/", ""),
            ("a-b_c.d", "a-b-c-d"),
        ] {
            assert_eq!(project_slug(path), slug, "{path}");
        }
    }

    #[test]
    fn the_projects_dir_follows_cursor_data_dir_only() {
        let home = Some(PathBuf::from("/home/me"));
        let ws = Path::new("/w");
        assert_eq!(
            projects_dir_from(None, home.clone(), ws),
            Some(PathBuf::from("/home/me/.cursor/projects"))
        );
        assert_eq!(
            projects_dir_from(Some("   ".into()), home.clone(), ws),
            Some(PathBuf::from("/home/me/.cursor/projects"))
        );
        assert_eq!(
            projects_dir_from(Some("/data/cur".into()), home.clone(), ws),
            Some(PathBuf::from("/data/cur/projects"))
        );
        // Relative: the CLI resolves it in the folder it was started in.
        assert_eq!(
            projects_dir_from(Some("rel".into()), home, ws),
            Some(PathBuf::from("/w/rel/projects"))
        );
        assert_eq!(projects_dir_from(None, None, ws), None);

        // `CURSOR_CONFIG_DIR` moves the config home, not the projects.
        let env = AgentEnv::with_overrides(&[
            ("CURSOR_CONFIG_DIR", "/relocated/cursor"),
            ("CURSOR_DATA_DIR", ""),
        ]);
        let projects = projects_dir_for_env(&env, ws).expect("a home");
        assert!(
            projects.ends_with(".cursor/projects"),
            "{}",
            projects.display()
        );
        assert!(
            !projects.starts_with("/relocated"),
            "{}",
            projects.display()
        );
        let env = AgentEnv::with_overrides(&[("CURSOR_DATA_DIR", "/srv/cursor-data")]);
        assert_eq!(
            projects_dir_for_env(&env, ws),
            Some(PathBuf::from("/srv/cursor-data/projects"))
        );
    }

    /// A home set for the agent is the profile Cursor runs in.
    #[test]
    fn the_projects_dir_follows_the_agents_home() {
        let ws = Path::new("/w");
        #[cfg(windows)]
        const HOME_KEY: &str = "USERPROFILE";
        #[cfg(not(windows))]
        const HOME_KEY: &str = "HOME";
        let home = if cfg!(windows) {
            r"C:\isolated\me"
        } else {
            "/isolated/me"
        };
        let env = AgentEnv::with_overrides(&[(HOME_KEY, home), ("CURSOR_DATA_DIR", "")]);
        assert_eq!(
            projects_dir_for_env(&env, ws),
            Some(Path::new(home).join(".cursor").join("projects"))
        );
        // Relative: resolved in the folder the CLI runs in.
        let env = AgentEnv::with_overrides(&[(HOME_KEY, "isolated"), ("CURSOR_DATA_DIR", "")]);
        assert_eq!(
            projects_dir_for_env(&env, ws),
            Some(ws.join("isolated").join(".cursor").join("projects"))
        );
        // `CURSOR_DATA_DIR` still wins over it.
        let env = AgentEnv::with_overrides(&[(HOME_KEY, home), ("CURSOR_DATA_DIR", "/d")]);
        assert_eq!(
            projects_dir_for_env(&env, ws),
            Some(PathBuf::from("/d/projects"))
        );
    }

    #[test]
    fn trusting_writes_the_interactive_prompts_marker() {
        let projects = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("my proj");
        fs::create_dir(&workspace).unwrap();
        // What Cursor names in its refusal: the folder's real path.
        let real = crate::paths::simplify_verbatim_path(&fs::canonicalize(&workspace).unwrap())
            .to_string_lossy()
            .into_owned();

        assert_eq!(
            trust_workspace_at(projects.path(), Path::new(&real)).unwrap(),
            real
        );

        let marker = projects
            .path()
            .join(project_slug(&real))
            .join(TRUST_MARKER_FILE);
        let written = fs::read_to_string(&marker).unwrap();
        let value: serde_json::Value = serde_json::from_str(&written).unwrap();
        let fields = value.as_object().unwrap();
        assert_eq!(
            fields.keys().map(String::as_str).collect::<Vec<_>>(),
            ["trustedAt", "workspacePath"]
        );
        assert_eq!(value["workspacePath"], real.as_str());
        let trusted_at = value["trustedAt"].as_str().unwrap();
        assert!(
            chrono::DateTime::parse_from_rfc3339(trusted_at).is_ok() && trusted_at.ends_with('Z'),
            "{trusted_at}"
        );
        // `JSON.stringify(…, null, 2)`: two-space indent, no trailing newline.
        assert!(written.starts_with("{\n  \"trustedAt\": \""), "{written}");
        assert!(written.ends_with("\"\n}"), "{written}");

        // Nothing else lands in the projects dir.
        let entries: Vec<_> = fs::read_dir(projects.path()).unwrap().collect();
        assert_eq!(entries.len(), 1);
    }

    #[test]
    fn an_existing_marker_is_left_alone() {
        let projects = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let real = trust_workspace_at(projects.path(), workspace.path()).unwrap();
        let marker = projects
            .path()
            .join(project_slug(&real))
            .join(TRUST_MARKER_FILE);
        let theirs = "{\n  \"trustedAt\": \"2026-01-01T00:00:00.000Z\",\n  \"workspacePath\": \"x\",\n  \"trustMethod\": \"cli-flag\"\n}";
        fs::write(&marker, theirs).unwrap();
        trust_workspace_at(projects.path(), workspace.path()).unwrap();
        assert_eq!(fs::read_to_string(&marker).unwrap(), theirs);
    }

    #[test]
    fn only_an_existing_absolute_folder_is_trusted() {
        let projects = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("file.txt");
        fs::write(&file, "").unwrap();
        for refused in [
            PathBuf::from("relative/dir"),
            root.path().join("missing"),
            file,
        ] {
            assert!(
                trust_workspace_at(projects.path(), &refused).is_err(),
                "{}",
                refused.display()
            );
        }
        assert_eq!(fs::read_dir(projects.path()).unwrap().count(), 0);
    }

    /// The path is not resolved again: Cursor named it, and Cursor keys the
    /// check by its exact text.
    #[cfg(unix)]
    #[test]
    fn the_path_is_keyed_as_given() {
        let projects = tempfile::tempdir().unwrap();
        let root = tempfile::tempdir().unwrap();
        let target = root.path().join("target");
        fs::create_dir(&target).unwrap();
        let link = root.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let given = link.to_string_lossy().into_owned();
        assert_eq!(trust_workspace_at(projects.path(), &link).unwrap(), given);
        assert!(projects
            .path()
            .join(project_slug(&given))
            .join(TRUST_MARKER_FILE)
            .is_file());
    }

    /// A `<slug>` that is a link out of the projects dir is not written
    /// through; a projects dir that is itself a link is followed.
    #[cfg(unix)]
    #[test]
    fn the_marker_stays_inside_the_projects_dir() {
        let root = tempfile::tempdir().unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let given = workspace.path().to_string_lossy().into_owned();

        let projects = root.path().join("projects");
        fs::create_dir(&projects).unwrap();
        let outside = root.path().join("outside");
        fs::create_dir(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, projects.join(project_slug(&given))).unwrap();
        assert!(trust_workspace_at(&projects, workspace.path()).is_err());
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);

        let real_projects = root.path().join("real-projects");
        fs::create_dir(&real_projects).unwrap();
        let linked = root.path().join("linked-projects");
        std::os::unix::fs::symlink(&real_projects, &linked).unwrap();
        trust_workspace_at(&linked, workspace.path()).unwrap();
        assert!(real_projects
            .join(project_slug(&given))
            .join(TRUST_MARKER_FILE)
            .is_file());
    }

    /// `/` has no project folder in Cursor (its slug is empty): writing one
    /// would put the marker in the projects dir itself.
    #[cfg(unix)]
    #[test]
    fn the_root_is_not_trusted() {
        let projects = tempfile::tempdir().unwrap();
        assert!(trust_workspace_at(projects.path(), Path::new("/")).is_err());
        assert_eq!(fs::read_dir(projects.path()).unwrap().count(), 0);
    }
}
