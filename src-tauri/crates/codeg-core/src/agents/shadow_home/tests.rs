//! Shadow homes on fixture trees under a temp dir: never a real home.

use super::*;

fn layout() -> &'static ShadowLayout {
    codex_layout().expect("the Codex record has a shadow layout")
}

#[test]
fn auth_and_the_other_private_entries_are_never_shared() {
    let layout = layout();
    for private in [
        "auth.json",
        "auth.lock",
        "models_cache.json",
        "cache",
        "memories",
        "log",
        "tmp",
        ".tmp",
        "ipc",
        "secrets",
        ".sandbox",
        "installation_id",
        "state_5.sqlite",
        "something-new",
    ] {
        assert!(!is_shared(layout, private), "{private} is shared");
    }
    for shared in [
        "sessions",
        "thread-writer-locks",
        ".tmp/bundled-marketplaces",
        "config.toml",
        "codeg-model-catalog.json",
        "AGENTS.md",
        "AGENTS.override.md",
        "history.jsonl",
        "session_index.jsonl",
        "session_index.jsonl.lock",
        ".credentials.json",
    ] {
        assert!(is_shared(layout, shared), "{shared} is not shared");
    }
    assert!(!is_shared(layout, "AGENTS.md.codeg-conflict-20261222T000000Z"));
    assert!(layout.is_lock("thread-writer-locks"));
    assert!(layout.is_lock("session_index.jsonl.lock"));
    assert!(!layout.is_lock("sessions"));
}

#[test]
fn globs_match_runs_of_characters() {
    assert!(glob_match("AGENTS*.md", "AGENTS.md"));
    assert!(glob_match("AGENTS*.md", "AGENTS.override.md"));
    assert!(!glob_match("AGENTS*.md", "AGENTS.md.bak"));
    assert!(!glob_match("AGENTS*.md", "agents.md"));
    assert!(glob_match("a*b*c", "a-b-b-c"));
    assert!(!glob_match("a*b*c", "a-c"));
}

#[cfg(unix)]
mod unix {
    use std::os::unix::fs::{symlink, PermissionsExt};

    use super::*;

    struct Tree {
        _tmp: tempfile::TempDir,
        base: PathBuf,
        shadow: PathBuf,
        data_dir: PathBuf,
    }

    /// A base with a config, two instruction files, a session and a login;
    /// the shadow where the resolver puts an added Codex account.
    fn tree() -> Tree {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().join("base");
        fs::create_dir_all(base.join("sessions/2026/12/22")).unwrap();
        fs::write(base.join("sessions/2026/12/22/rollout-a.jsonl"), "{}\n").unwrap();
        fs::write(base.join("config.toml"), "model = \"gpt\"\n").unwrap();
        fs::write(base.join("AGENTS.md"), "base rules\n").unwrap();
        fs::write(base.join("AGENTS.override.md"), "override\n").unwrap();
        fs::write(base.join("auth.json"), "{\"base\":true}").unwrap();
        let data_dir = tmp.path().join("data");
        let shadow = data_dir.join(AGENT_HOMES_DIR).join("codex@work");
        Tree {
            _tmp: tmp,
            base,
            shadow,
            data_dir,
        }
    }

    fn link_of(path: &Path) -> Option<PathBuf> {
        fs::read_link(path).ok()
    }

    #[test]
    fn a_shadow_is_laid_out_from_scratch() {
        let t = tree();
        let report = ensure_layout(&t.shadow, &t.base, layout()).unwrap();
        assert!(report.conflicts.is_empty(), "{:?}", report.conflicts);

        for dir in &layout().shared_dirs {
            let link = rel_path(&t.shadow, dir);
            assert_eq!(link_of(&link), Some(rel_path(&t.base, dir)), "{dir}");
            // The base got the directory, as Codex would make it.
            assert!(rel_path(&t.base, dir).is_dir(), "{dir}");
        }
        for file in ["config.toml", "AGENTS.md", "AGENTS.override.md", "history.jsonl"] {
            assert_eq!(link_of(&t.shadow.join(file)), Some(t.base.join(file)), "{file}");
        }
        // Reads and writes land in the base.
        assert_eq!(
            fs::read_to_string(t.shadow.join("config.toml")).unwrap(),
            "model = \"gpt\"\n"
        );
        assert!(t
            .shadow
            .join("sessions/2026/12/22/rollout-a.jsonl")
            .is_file());
        // `.tmp` is the shadow's own; only the bundled marketplaces in it
        // are the base's.
        assert!(fs::symlink_metadata(t.shadow.join(".tmp")).unwrap().is_dir());
        // The login stays the shadow's: none until it signs in.
        assert!(!exists(&t.shadow.join("auth.json")));
        let mode = fs::metadata(&t.shadow).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        // Nothing of Codeg's is written into the base.
        let mut names = list_names(&t.base).unwrap();
        names.retain(|name| name.starts_with(".codeg"));
        assert!(names.is_empty(), "{names:?}");

        // Run again: nothing to do.
        let again = ensure_layout(&t.shadow, &t.base, layout()).unwrap();
        assert_eq!(again, LayoutReport::default());
    }

    #[test]
    fn a_link_that_leads_elsewhere_is_pointed_back() {
        let t = tree();
        ensure_layout(&t.shadow, &t.base, layout()).unwrap();
        let elsewhere = t.data_dir.join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        fs::remove_file(t.shadow.join("skills")).unwrap();
        symlink(&elsewhere, t.shadow.join("skills")).unwrap();

        let report = ensure_layout(&t.shadow, &t.base, layout()).unwrap();
        assert_eq!(
            report.actions,
            [LayoutAction::Repointed {
                link: t.shadow.join("skills"),
                target: t.base.join("skills"),
            }]
        );
        assert_eq!(link_of(&t.shadow.join("skills")), Some(t.base.join("skills")));
        assert!(elsewhere.is_dir(), "what the old link led to stays");
    }

    #[test]
    fn a_conflict_is_left_alone_until_repaired_then_kept_aside() {
        let t = tree();
        ensure_layout(&t.shadow, &t.base, layout()).unwrap();
        // An editor's atomic save replaced the link with a file.
        fs::remove_file(t.shadow.join("config.toml")).unwrap();
        fs::write(t.shadow.join("config.toml"), "edited in the shadow\n").unwrap();

        let report = ensure_layout(&t.shadow, &t.base, layout()).unwrap();
        let expected = vec![Conflict {
            path: t.shadow.join("config.toml"),
            reason: ConflictReason::Unexpected,
        }];
        assert_eq!(report.conflicts, expected);
        assert_eq!(
            fs::read_to_string(t.shadow.join("config.toml")).unwrap(),
            "edited in the shadow\n"
        );
        assert_eq!(conflicts(&t.shadow, &t.base, layout()).unwrap(), expected);
        assert_eq!(
            fs::read_to_string(t.base.join("config.toml")).unwrap(),
            "model = \"gpt\"\n"
        );

        let moved = repair(&t.shadow, &t.base, layout()).unwrap();
        assert_eq!(moved.len(), 1);
        assert_eq!(moved[0].from, t.shadow.join("config.toml"));
        let aside = moved[0].to.file_name().unwrap().to_string_lossy().into_owned();
        assert!(aside.starts_with("config.toml.codeg-conflict-"), "{aside}");
        assert_eq!(
            fs::read_to_string(&moved[0].to).unwrap(),
            "edited in the shadow\n"
        );
        assert_eq!(
            link_of(&t.shadow.join("config.toml")),
            Some(t.base.join("config.toml"))
        );
        assert!(conflicts(&t.shadow, &t.base, layout()).unwrap().is_empty());
    }

    #[test]
    fn live_locks_are_never_touched() {
        let t = tree();
        ensure_layout(&t.shadow, &t.base, layout()).unwrap();
        // A real lock dir with a held lock where the link belongs, and a
        // lock file link that leads elsewhere.
        fs::remove_file(t.shadow.join("thread-writer-locks")).unwrap();
        fs::create_dir_all(t.shadow.join("thread-writer-locks")).unwrap();
        fs::write(t.shadow.join("thread-writer-locks/thread-1.lock"), "").unwrap();
        let other = t.data_dir.join("other.lock");
        fs::write(&other, "").unwrap();
        fs::remove_file(t.shadow.join("session_index.jsonl.lock")).unwrap();
        symlink(&other, t.shadow.join("session_index.jsonl.lock")).unwrap();

        let report = ensure_layout(&t.shadow, &t.base, layout()).unwrap();
        let mut reasons: Vec<(PathBuf, ConflictReason)> = report
            .conflicts
            .iter()
            .map(|conflict| (conflict.path.clone(), conflict.reason))
            .collect();
        reasons.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            reasons,
            [
                (t.shadow.join("session_index.jsonl.lock"), ConflictReason::Lock),
                (t.shadow.join("thread-writer-locks"), ConflictReason::Lock),
            ]
        );
        assert!(report.actions.is_empty(), "{:?}", report.actions);

        // Repair leaves them too.
        assert!(repair(&t.shadow, &t.base, layout()).unwrap().is_empty());
        assert!(t.shadow.join("thread-writer-locks/thread-1.lock").is_file());
        assert_eq!(link_of(&t.shadow.join("session_index.jsonl.lock")), Some(other));
        assert_eq!(conflicts(&t.shadow, &t.base, layout()).unwrap().len(), 2);
    }

    #[test]
    fn a_private_entry_that_became_a_link_is_unlinked() {
        let t = tree();
        ensure_layout(&t.shadow, &t.base, layout()).unwrap();
        symlink(t.base.join("auth.json"), t.shadow.join("auth.json")).unwrap();
        fs::create_dir_all(t.base.join("cache")).unwrap();
        symlink(t.base.join("cache"), t.shadow.join("cache")).unwrap();
        fs::remove_file(t.shadow.join(".tmp/bundled-marketplaces")).unwrap();
        fs::remove_dir(t.shadow.join(".tmp")).unwrap();
        fs::create_dir_all(t.base.join(".tmp")).unwrap();
        symlink(t.base.join(".tmp"), t.shadow.join(".tmp")).unwrap();

        let report = ensure_layout(&t.shadow, &t.base, layout()).unwrap();
        assert!(report.conflicts.is_empty(), "{:?}", report.conflicts);
        for private in ["auth.json", "cache", ".tmp"] {
            assert!(
                report.actions.contains(&LayoutAction::Unlinked {
                    link: t.shadow.join(private),
                }),
                "{private}: {:?}",
                report.actions
            );
        }
        assert!(!exists(&t.shadow.join("auth.json")));
        assert!(!exists(&t.shadow.join("cache")));
        // The base's own are untouched.
        assert_eq!(
            fs::read_to_string(t.base.join("auth.json")).unwrap(),
            "{\"base\":true}"
        );
        assert!(t.base.join("cache").is_dir());
        // `.tmp` is the shadow's again, with the marketplaces linked in it.
        assert!(fs::symlink_metadata(t.shadow.join(".tmp")).unwrap().is_dir());
        assert_eq!(
            link_of(&t.shadow.join(".tmp/bundled-marketplaces")),
            Some(t.base.join(".tmp/bundled-marketplaces"))
        );
    }

    #[test]
    fn auth_json_must_be_a_regular_file() {
        let t = tree();
        ensure_layout(&t.shadow, &t.base, layout()).unwrap();
        fs::create_dir_all(t.shadow.join("auth.json")).unwrap();
        let report = ensure_layout(&t.shadow, &t.base, layout()).unwrap();
        assert_eq!(
            report.conflicts,
            [Conflict {
                path: t.shadow.join("auth.json"),
                reason: ConflictReason::AuthNotFile,
            }]
        );
        let moved = repair(&t.shadow, &t.base, layout()).unwrap();
        assert_eq!(moved.len(), 1);
        assert!(moved[0].to.is_dir());
        assert!(!exists(&t.shadow.join("auth.json")));

        // A regular file is the shadow's sign-in: left alone.
        fs::write(t.shadow.join("auth.json"), "{}").unwrap();
        assert!(conflicts(&t.shadow, &t.base, layout()).unwrap().is_empty());
    }

    #[test]
    fn a_shadow_that_is_its_base_is_refused() {
        let t = tree();
        assert!(matches!(
            ensure_layout(&t.base, &t.base, layout()),
            Err(ShadowError::ShadowIsBase { .. })
        ));
        // Another spelling of the same folder too.
        let alias = t.base.join("..").join("base");
        assert!(matches!(
            ensure_layout(&alias, &t.base, layout()),
            Err(ShadowError::ShadowIsBase { .. })
        ));
        assert!(t.base.join("config.toml").is_file());
        // A base that isn't there.
        assert!(matches!(
            ensure_layout(&t.shadow, &t.data_dir.join("nowhere"), layout()),
            Err(ShadowError::BaseMissing { .. })
        ));
    }

    /// A shadow path that is itself a link, to another folder or the base,
    /// or a file, is refused before anything is made, changed or moved; what
    /// it leads to stays as it was.
    #[test]
    fn a_shadow_that_is_a_link_or_a_file_is_refused() {
        let t = tree();
        let elsewhere = t.data_dir.join("elsewhere");
        fs::create_dir_all(&elsewhere).unwrap();
        fs::write(elsewhere.join("config.toml"), "model = \"other\"\n").unwrap();
        fs::create_dir_all(t.shadow.parent().unwrap()).unwrap();
        let listing = |dir: &Path| -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        };
        for target in [&elsewhere, &t.base] {
            let before = listing(target);
            symlink(target, &t.shadow).unwrap();
            let refused = |result: Result<(), ShadowError>| match result {
                Err(ShadowError::ShadowNotDir { path }) => assert_eq!(path, t.shadow),
                other => panic!("{other:?}"),
            };
            refused(ensure_layout(&t.shadow, &t.base, layout()).map(|_| ()));
            refused(repair(&t.shadow, &t.base, layout()).map(|_| ()));
            refused(conflicts(&t.shadow, &t.base, layout()).map(|_| ()));
            assert_eq!(link_of(&t.shadow).as_ref(), Some(target));
            assert_eq!(listing(target), before, "{}", target.display());
            fs::remove_file(&t.shadow).unwrap();
        }
        assert_eq!(
            fs::read_to_string(elsewhere.join("config.toml")).unwrap(),
            "model = \"other\"\n"
        );
        assert_eq!(
            fs::read_to_string(t.base.join("config.toml")).unwrap(),
            "model = \"gpt\"\n"
        );

        fs::write(&t.shadow, "not a folder").unwrap();
        assert!(matches!(
            ensure_layout(&t.shadow, &t.base, layout()),
            Err(ShadowError::ShadowNotDir { .. })
        ));
        assert_eq!(fs::read_to_string(&t.shadow).unwrap(), "not a folder");
    }

    #[test]
    fn an_instruction_file_the_base_dropped_is_unlinked() {
        let t = tree();
        ensure_layout(&t.shadow, &t.base, layout()).unwrap();
        fs::remove_file(t.base.join("AGENTS.override.md")).unwrap();
        fs::write(t.base.join("AGENTS.team.md"), "team\n").unwrap();
        let report = ensure_layout(&t.shadow, &t.base, layout()).unwrap();
        assert!(report.actions.contains(&LayoutAction::Unlinked {
            link: t.shadow.join("AGENTS.override.md"),
        }));
        assert!(report.actions.contains(&LayoutAction::Linked {
            link: t.shadow.join("AGENTS.team.md"),
            target: t.base.join("AGENTS.team.md"),
        }));
        // One only the shadow has, as a real file, is a conflict.
        fs::write(t.shadow.join("AGENTS.local.md"), "mine\n").unwrap();
        assert_eq!(
            conflicts(&t.shadow, &t.base, layout()).unwrap(),
            [Conflict {
                path: t.shadow.join("AGENTS.local.md"),
                reason: ConflictReason::Unexpected,
            }]
        );
    }

    #[test]
    fn a_lock_that_is_a_link_is_never_unlinked() {
        let t = tree();
        ensure_layout(&t.shadow, &t.base, layout()).unwrap();
        let held = t.data_dir.join("held.lock");
        fs::write(&held, "").unwrap();
        symlink(&held, t.shadow.join("auth.lock")).unwrap();
        symlink(&held, t.shadow.join("auth.json.lock")).unwrap();

        let report = ensure_layout(&t.shadow, &t.base, layout()).unwrap();
        let mut found: Vec<(PathBuf, ConflictReason)> = report
            .conflicts
            .iter()
            .map(|conflict| (conflict.path.clone(), conflict.reason))
            .collect();
        found.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            found,
            [
                (t.shadow.join("auth.json.lock"), ConflictReason::Lock),
                (t.shadow.join("auth.lock"), ConflictReason::Lock),
            ]
        );
        assert!(report.actions.is_empty(), "{:?}", report.actions);
        // Repair leaves them as well.
        assert!(repair(&t.shadow, &t.base, layout()).unwrap().is_empty());
        for lock in ["auth.lock", "auth.json.lock"] {
            assert_eq!(link_of(&t.shadow.join(lock)), Some(held.clone()), "{lock}");
        }
    }

    #[test]
    fn an_auth_json_with_another_hard_link_is_a_conflict() {
        let t = tree();
        ensure_layout(&t.shadow, &t.base, layout()).unwrap();
        fs::hard_link(t.base.join("auth.json"), t.shadow.join("auth.json")).unwrap();
        assert_eq!(
            conflicts(&t.shadow, &t.base, layout()).unwrap(),
            [Conflict {
                path: t.shadow.join("auth.json"),
                reason: ConflictReason::AuthShared,
            }]
        );
        // Moved aside, the base's login is the same file as before.
        repair(&t.shadow, &t.base, layout()).unwrap();
        assert!(!exists(&t.shadow.join("auth.json")));
        assert_eq!(
            fs::read_to_string(t.base.join("auth.json")).unwrap(),
            "{\"base\":true}"
        );
    }

    /// Between planning and applying, an editor replaced a link with a real
    /// file: the step re-reads it and leaves the file, as a conflict.
    #[test]
    fn a_link_that_became_a_file_meanwhile_is_left_alone() {
        let t = tree();
        ensure_layout(&t.shadow, &t.base, layout()).unwrap();
        let elsewhere = t.data_dir.join("elsewhere.md");
        fs::write(&elsewhere, "elsewhere\n").unwrap();
        let link = t.shadow.join("AGENTS.md");
        fs::remove_file(&link).unwrap();
        symlink(&elsewhere, &link).unwrap();
        let planned = plan(&t.shadow, &t.base, layout()).unwrap();
        let step = LayoutAction::Repointed {
            link: link.clone(),
            target: t.base.join("AGENTS.md"),
        };
        assert!(planned.steps.contains(&step), "{:?}", planned.steps);

        fs::remove_file(&link).unwrap();
        fs::write(&link, "saved by an editor\n").unwrap();
        let dirs = BTreeSet::new();
        assert_eq!(
            apply(&step, &t.shadow, layout(), &dirs).unwrap(),
            Applied::Conflict(link.clone())
        );
        assert_eq!(fs::read_to_string(&link).unwrap(), "saved by an editor\n");

        // An unlink of a private link that is a real file now: left, and
        // no conflict (it is the shadow's own).
        let cache = t.shadow.join("cache");
        fs::create_dir_all(&cache).unwrap();
        let unlink = LayoutAction::Unlinked { link: cache.clone() };
        assert_eq!(
            apply(&unlink, &t.shadow, layout(), &dirs).unwrap(),
            Applied::Skipped
        );
        assert!(cache.is_dir());
    }

    #[test]
    fn only_a_real_directory_under_agent_homes_is_a_managed_home() {
        let t = tree();
        let homes = t.data_dir.join(AGENT_HOMES_DIR);
        let home = homes.join("codex@work");
        fs::create_dir_all(&home).unwrap();
        assert!(managed_home(&home, &t.data_dir));
        // A link in its place, the trash, a folder elsewhere, a nested one.
        symlink(&t.base, homes.join("codex@linked")).unwrap();
        assert!(!managed_home(&homes.join("codex@linked"), &t.data_dir));
        fs::create_dir_all(trash_dir(&t.data_dir)).unwrap();
        assert!(!managed_home(&trash_dir(&t.data_dir), &t.data_dir));
        assert!(!managed_home(&t.base, &t.data_dir));
        fs::create_dir_all(home.join("nested")).unwrap();
        assert!(!managed_home(&home.join("nested"), &t.data_dir));
        assert!(!managed_home(&homes.join("codex@missing"), &t.data_dir));
    }

    #[test]
    fn removing_a_login_takes_only_regular_files_of_the_home() {
        let t = tree();
        let home = t.data_dir.join(AGENT_HOMES_DIR).join("codex@work");
        fs::create_dir_all(home.join("sub")).unwrap();
        fs::write(home.join("auth.json"), "{\"mine\":true}").unwrap();
        fs::write(home.join("sub/auth.json"), "{\"nested\":true}").unwrap();
        fs::write(home.join("sub/other.json"), "kept").unwrap();
        fs::write(home.join("notes.txt"), "kept").unwrap();
        let other = t.data_dir.join(AGENT_HOMES_DIR).join("codex@other");
        fs::create_dir_all(&other).unwrap();
        symlink(t.base.join("auth.json"), other.join("auth.json")).unwrap();
        fs::create_dir_all(other.join(".credentials.json")).unwrap();
        symlink(home.join("sub"), other.join("sub")).unwrap();
        let files = vec![
            "auth.json".to_owned(),
            ".credentials.json".to_owned(),
            "../escape".to_owned(),
            "sub/auth.json".to_owned(),
            "sub/../notes.txt".to_owned(),
        ];

        // A link and a directory are left; what the link leads to as well.
        assert!(remove_login(&other, &files).unwrap().is_empty());
        assert!(fs::symlink_metadata(other.join("auth.json"))
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(other.join(".credentials.json").is_dir());
        assert_eq!(
            fs::read_to_string(t.base.join("auth.json")).unwrap(),
            "{\"base\":true}"
        );

        assert_eq!(
            remove_login(&home, &files).unwrap(),
            [home.join("auth.json"), home.join("sub/auth.json")]
        );
        assert!(!exists(&home.join("auth.json")));
        assert!(!exists(&home.join("sub/auth.json")));
        assert!(home.join("sub/other.json").is_file());
        assert!(home.join("notes.txt").is_file());
    }

    #[test]
    fn a_home_goes_to_the_trash_in_one_rename() {
        let t = tree();
        let home = t.data_dir.join(AGENT_HOMES_DIR).join("codex@work");
        ensure_layout(&home, &t.base, layout()).unwrap();
        fs::write(home.join("auth.json"), "{}").unwrap();
        let to = trash_home(&home, &t.data_dir).unwrap();
        assert!(!exists(&home));
        assert!(to.starts_with(trash_dir(&t.data_dir)), "{to:?}");
        let name = to.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.starts_with("codex@work-"), "{name}");
        // Moved whole: its links still say where they led, nothing in the
        // base changed.
        assert_eq!(link_of(&to.join("sessions")), Some(t.base.join("sessions")));
        assert!(to.join("auth.json").is_file());
        assert!(t.base.join("sessions/2026/12/22/rollout-a.jsonl").is_file());
        assert_eq!(
            fs::read_to_string(t.base.join("config.toml")).unwrap(),
            "model = \"gpt\"\n"
        );

        // Never a link, nor a folder Codeg didn't make.
        let linked = t.data_dir.join(AGENT_HOMES_DIR).join("codex@linked");
        symlink(&t.base, &linked).unwrap();
        assert!(matches!(
            trash_home(&linked, &t.data_dir),
            Err(ShadowError::NotManaged { .. })
        ));
        assert!(matches!(
            trash_home(&t.base, &t.data_dir),
            Err(ShadowError::NotManaged { .. })
        ));
        assert!(fs::symlink_metadata(&linked).is_ok());
        assert!(t.base.join("config.toml").is_file());
    }

    #[test]
    fn shadow_homes_are_offered_where_links_work() {
        let t = tree();
        fs::create_dir_all(&t.data_dir).unwrap();
        assert!(supports_shadow_homes(&t.base, &t.data_dir));
        // The probe leaves nothing behind.
        let left: Vec<String> = list_names(&t.data_dir.join(AGENT_HOMES_DIR))
            .unwrap()
            .into_iter()
            .filter(|name| name.starts_with(PROBE_PREFIX))
            .collect();
        assert!(left.is_empty(), "{left:?}");
    }
}

#[cfg(windows)]
mod windows {
    use super::*;

    /// No directory link is made on Windows (§16.6), so the probe fails and
    /// the add-account dialog offers only "Separate folder"; the file
    /// symlink and the volume check compile and run here.
    #[test]
    fn shadow_homes_are_not_offered_on_windows() {
        let tmp = tempfile::tempdir().unwrap();
        let target = tmp.path().join("dir");
        fs::create_dir_all(&target).unwrap();
        let err = create_dir_link(&target, &tmp.path().join("link")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::Unsupported);
        assert!(!supports_shadow_homes(tmp.path(), tmp.path()));
        // Same volume, local: only the links decide.
        assert!(same_local_volume(tmp.path(), tmp.path()));
        assert!(!same_local_volume(
            tmp.path(),
            Path::new(r"\\server\share\codeg")
        ));
    }
}
