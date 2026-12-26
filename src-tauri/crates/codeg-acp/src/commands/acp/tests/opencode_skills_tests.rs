//! OpenCode skill storage tests.

use super::*;

/// OpenCode 2 reads skills under its own config directory — which follows
/// `OPENCODE_CONFIG_DIR`, then `XDG_CONFIG_HOME` — from both `skills/` and
/// `skill/`, besides the shared `~/.agents/skills`; in a project from
/// `.opencode/skills`, `.opencode/skill` and `.agents/skills`.
#[test]
fn opencode_skill_roots_follow_its_config_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let (xdg, own) = (tmp.path().join("xdg"), tmp.path().join("own"));
    // `~/.agents/skills` is read under `temp_env`'s lock, like the spec:
    // another test may be pointing HOME at a home of its own meanwhile.
    let shared = || home_dir_or_default().join(".agents").join("skills");
    temp_env::with_vars(
        [
            ("OPENCODE_CONFIG_DIR", None::<&Path>),
            ("XDG_CONFIG_HOME", Some(xdg.as_path())),
        ],
        || {
            let shared = shared();
            let spec = skill_storage_spec(AgentType::OpenCode).expect("OpenCode has a store");
            assert_eq!(spec.kind, SkillStorageKind::SkillDirectoryOrMarkdownFile);
            assert_eq!(
                spec.global_dirs,
                vec![
                    xdg.join("opencode").join("skills"),
                    xdg.join("opencode").join("skill"),
                    shared.clone(),
                ]
            );
            assert_eq!(
                spec.project_rel_dirs,
                vec![".opencode/skills", ".opencode/skill", ".agents/skills"]
            );
        },
    );
    temp_env::with_vars(
        [
            ("OPENCODE_CONFIG_DIR", Some(own.as_path())),
            ("XDG_CONFIG_HOME", Some(xdg.as_path())),
        ],
        || {
            let shared = shared();
            let spec = skill_storage_spec(AgentType::OpenCode).expect("OpenCode has a store");
            assert_eq!(
                spec.global_dirs,
                vec![own.join("skills"), own.join("skill"), shared.clone()]
            );
        },
    );
}
