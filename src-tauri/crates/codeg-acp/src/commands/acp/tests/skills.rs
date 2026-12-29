//! Tests of the `skills` area.

use super::*;

#[test]
fn kimi_code_skill_storage_spec_targets_kimi_home() {
    // `resolve_kimi_code_home_dir()` reads the process-wide `$HOME` (when
    // `KIMI_CODE_HOME` is unset), and other tests mutate HOME via `temp_env`.
    // Pin it (and clear `KIMI_CODE_HOME`) so the spec and the expected path
    // resolve against one consistent home instead of racing a concurrent
    // HOME-mutating test. Deriving `expected` from the same production helper
    // keeps it correct on Windows, where `dirs::home_dir()` ignores HOME.
    let tmp = tempfile::tempdir().expect("tempdir");
    temp_env::with_vars(
        [
            ("HOME", Some(tmp.path())),
            ("KIMI_CODE_HOME", None::<&std::path::Path>),
        ],
        || {
            let spec =
                skill_storage_spec(AgentType::KimiCode).expect("Kimi Code supports skills");
            assert_eq!(spec.kind, SkillStorageKind::SkillDirectoryOnly);
            assert_eq!(
                spec.project_rel_dirs,
                vec![".kimi-code/skills", ".agents/skills"]
            );
            // Kimi-native dir first (preferred link target), shared
            // cross-agent store second. The two hang off DIFFERENT bases:
            // the brand dir off the data home `KIMI_CODE_HOME` moves, the
            // shared store off the OS home it does not.
            let expected = vec![
                crate::parsers::kimi_code::resolve_kimi_code_home_dir().join("skills"),
                home_dir_or_default().join(".agents").join("skills"),
            ];
            assert_eq!(spec.global_dirs, expected);
        },
    );
}

#[test]
fn kimi_code_skill_storage_spec_shared_store_ignores_kimi_code_home() {
    // `KIMI_CODE_HOME` relocates Kimi's own `skills/` dir but NOT the
    // shared `~/.agents/skills` store: upstream's `userRoots(homeDir,
    // osHomeDir)` joins the brand dirs onto the data home and the generic
    // dirs onto the OS home. Getting this backwards would silently point
    // the shared column at a directory nothing reads.
    let home = tempfile::tempdir().expect("tempdir");
    let kimi_home = tempfile::tempdir().expect("tempdir");
    temp_env::with_vars(
        [
            ("HOME", Some(home.path())),
            ("KIMI_CODE_HOME", Some(kimi_home.path())),
        ],
        || {
            let spec =
                skill_storage_spec(AgentType::KimiCode).expect("Kimi Code supports skills");
            assert_eq!(
                spec.global_dirs[0],
                kimi_home.path().join("skills"),
                "the brand dir follows KIMI_CODE_HOME"
            );
            assert_eq!(
                spec.global_dirs[1],
                home_dir_or_default().join(".agents").join("skills"),
                "the shared store follows the OS home, not KIMI_CODE_HOME"
            );
        },
    );
}

#[test]
fn codebuddy_skill_storage_spec_reads_its_own_and_the_shared_store() {
    let tmp = tempfile::tempdir().expect("tempdir");
    temp_env::with_vars([("HOME", Some(tmp.path()))], || {
        let spec = skill_storage_spec(AgentType::CodeBuddy).expect("CodeBuddy supports skills");
        assert_eq!(spec.kind, SkillStorageKind::SkillDirectoryOnly);
        assert_eq!(
            spec.project_rel_dirs,
            vec![".codebuddy/skills", ".agents/skills"]
        );
        // CodeBuddy's own dir first (the link target), the shared store second.
        assert_eq!(
            spec.global_dirs,
            vec![
                home_dir_or_default().join(".codebuddy").join("skills"),
                home_dir_or_default().join(".agents").join("skills"),
            ]
        );
    });
}

#[test]
fn pi_skill_storage_spec_targets_pi_agent_dir() {
    // `pi_agent_dir()` and `home_dir_or_default()` both read the process-wide
    // `$HOME`, and other tests mutate HOME via `temp_env`. Pin it (and clear
    // the BYO `PI_CODING_AGENT_DIR` override) so this test serializes against
    // those mutators through temp_env's shared lock and reads one consistent
    // home for both the spec and the expected paths. Deriving `expected` from
    // the same production helpers keeps it correct on Windows, where
    // `dirs::home_dir()` ignores the pinned HOME.
    let tmp = tempfile::tempdir().expect("tempdir");
    temp_env::with_vars(
        [
            ("HOME", Some(tmp.path())),
            ("PI_CODING_AGENT_DIR", None::<&std::path::Path>),
        ],
        || {
            let spec = skill_storage_spec(AgentType::Pi).expect("Pi supports skills");
            // pi's native dir accepts standalone `.md` files, like Codex.
            assert_eq!(spec.kind, SkillStorageKind::SkillDirectoryOrMarkdownFile);
            assert_eq!(spec.project_rel_dirs, vec![".pi/skills", ".agents/skills"]);
            // Native pi dir first (preferred link target), shared store second.
            let expected = vec![
                pi_agent_dir().join("skills"),
                home_dir_or_default().join(".agents").join("skills"),
            ];
            assert_eq!(spec.global_dirs, expected);
        },
    );
}

#[test]
fn deepseek_skill_storage_spec_mirrors_dsh_skill_roots() {
    // Both resolvers read the process-wide `$HOME` when their env override
    // is unset, and other tests mutate HOME via `temp_env`. Pin it (and
    // clear both overrides) so the spec and the expected paths resolve
    // against one consistent home. `expected` comes from the same
    // production helpers so this stays correct on Windows, where
    // `dirs::home_dir()` ignores the pinned HOME.
    let tmp = tempfile::tempdir().expect("tempdir");
    temp_env::with_vars(
        [
            ("HOME", Some(tmp.path())),
            ("DSH_HOME", None::<&std::path::Path>),
            ("DSH_AGENTS_HOME", None::<&std::path::Path>),
        ],
        || {
            let spec =
                skill_storage_spec(AgentType::DeepSeek).expect("DeepSeek supports skills");
            // `dsh-skill-filesystem` discovers directory bundles AND flat
            // `.md` files, like Codex and pi.
            assert_eq!(spec.kind, SkillStorageKind::SkillDirectoryOrMarkdownFile);
            assert_eq!(spec.project_rel_dirs, vec![".dsh/skills", ".agents/skills"]);
            // Harness-native dir first (preferred link target), shared
            // cross-agent store second.
            let expected = vec![
                crate::parsers::deepseek::resolve_dsh_home_dir().join("skills"),
                crate::parsers::deepseek::resolve_dsh_agents_home_dir().join("skills"),
            ];
            assert_eq!(spec.global_dirs, expected);
            // The product CLI owns `$DSH_HOME/skills/.system` (the provider
            // sets `skipSystem` on that root), so codeg never writes there.
            assert!(is_read_only_skill_path(
                AgentType::DeepSeek,
                &expected[0].join(".system").join("imagegen")
            ));
            assert!(!is_read_only_skill_path(
                AgentType::DeepSeek,
                &expected[0].join("my-skill")
            ));
        },
    );
}

fn write_skill_md(name: &str, body: &str) -> (PathBuf, PathBuf) {
    let dir = unique_test_dir(name);
    let path = dir.join("SKILL.md");
    std::fs::write(&path, body).expect("write skill markdown");
    (dir, path)
}

#[test]
fn frontmatter_scalar_strips_quotes_and_rejects_blocks() {
    assert_eq!(
        parse_frontmatter_scalar(" \"hello world\"  ").as_deref(),
        Some("hello world")
    );
    assert_eq!(
        parse_frontmatter_scalar(" 'single quoted' ").as_deref(),
        Some("single quoted")
    );
    assert_eq!(
        parse_frontmatter_scalar("  unquoted value  ").as_deref(),
        Some("unquoted value")
    );
    assert_eq!(parse_frontmatter_scalar("   ").as_deref(), None);
    assert_eq!(parse_frontmatter_scalar(" |").as_deref(), None);
    assert_eq!(parse_frontmatter_scalar(" > folded").as_deref(), None);
}

#[test]
fn skill_description_reads_top_level_description() {
    let (dir, path) = write_skill_md(
        "skill-top-desc",
        "---\nname: demo\ndescription: top level desc\n---\nbody\n",
    );
    assert_eq!(
        read_skill_description(&path).as_deref(),
        Some("top level desc")
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn skill_description_prefers_nested_short_description() {
    let (dir, path) = write_skill_md(
        "skill-short-desc",
        "---\nname: demo\ndescription: long fallback\nmetadata:\n  short-description: pithy summary\n---\nbody\n",
    );
    assert_eq!(
        read_skill_description(&path).as_deref(),
        Some("pithy summary")
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn skill_description_falls_back_when_no_short() {
    let (dir, path) = write_skill_md(
        "skill-fallback",
        "---\nname: demo\ndescription: \"quoted fallback\"\nmetadata:\n  other: value\n---\nbody\n",
    );
    assert_eq!(
        read_skill_description(&path).as_deref(),
        Some("quoted fallback")
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn skill_description_ignores_nested_description_key() {
    // A nested `description:` (e.g. inside `metadata:` or a tool block)
    // must not be picked up as the top-level fallback.
    let (dir, path) = write_skill_md(
        "skill-nested-desc",
        "---\nname: demo\nmetadata:\n  description: nested only\n---\nbody\n",
    );
    assert_eq!(read_skill_description(&path), None);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn skill_description_requires_frontmatter_fence() {
    let (dir, path) = write_skill_md(
        "skill-no-fence",
        "name: demo\ndescription: not really frontmatter\n",
    );
    assert_eq!(read_skill_description(&path), None);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn skill_description_stops_at_closing_fence() {
    let (dir, path) = write_skill_md(
        "skill-closed",
        "---\nname: demo\n---\ndescription: in body, not frontmatter\n",
    );
    assert_eq!(read_skill_description(&path), None);
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn skill_description_handles_utf8_content() {
    let (dir, path) = write_skill_md(
        "skill-utf8",
        "---\nname: demo\ndescription: 中文 描述 🚀\n---\nbody\n",
    );
    assert_eq!(
        read_skill_description(&path).as_deref(),
        Some("中文 描述 🚀")
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn skill_description_returns_none_for_missing_file() {
    let dir = unique_test_dir("skill-missing");
    let path = dir.join("does-not-exist.md");
    assert_eq!(read_skill_description(&path), None);
    let _ = std::fs::remove_dir_all(dir);
}
