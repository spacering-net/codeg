//! ZCode skill storage tests.

use super::*;

/// The ZCode runtime reads user skills from the home Node's `os.homedir()`
/// names, `HOME` or on Windows `USERPROFILE`, and ignores `ZCODE_HOME`, so
/// the managed stores follow that variable and not `ZCODE_HOME`. On
/// Windows this also proves `USERPROFILE` wins over the profile folder
/// `dirs::home_dir()` would have named.
#[test]
fn zcode_skill_roots_hang_off_the_os_home_not_zcode_home() {
    let tmp = tempfile::tempdir().unwrap();
    let (home, relocated) = (tmp.path().join("home"), tmp.path().join("relocated"));
    temp_env::with_vars(
        [
            (CHILD_HOME_KEY, Some(&home)),
            ("ZCODE_HOME", Some(&relocated)),
        ],
        || {
            let spec = skill_storage_spec(AgentType::ZCode).expect("ZCode declares a store");
            assert_eq!(spec.kind, SkillStorageKind::SkillDirectoryOnly);
            assert_eq!(
                spec.global_dirs,
                vec![
                    home.join(".zcode").join("skills"),
                    home.join(".agents").join("skills"),
                ]
            );
            assert_eq!(
                spec.project_rel_dirs,
                vec![".zcode/skills", ".agents/skills"]
            );
        },
    );
}

/// Node falls back to the account's home only when the variable is unset;
/// an empty one is treated the same, since it names no folder to manage.
#[test]
fn zcode_home_is_the_home_variable_or_the_account_home() {
    let account = account_home_dir().unwrap_or_else(home_dir_or_default);
    assert_eq!(node_home_from(None), account);
    assert_eq!(node_home_from(Some("".into())), account);
    let pinned = std::env::temp_dir().join("codeg-zcode-home");
    assert_eq!(node_home_from(Some(pinned.clone().into())), pinned);
}
