//! The store on disk: the pointer, rollback on a failed first start, GC,
//! receipts. No program is run.

use std::path::Path;

use chrono::{DateTime, TimeDelta, Utc};

use super::*;
use crate::runtime_store::install::sha256_bytes;
use crate::runtime_store::store::{
    file_identity, join_relative, read_json, write_json, Activation, CheckedCopy, Unusable,
    HELD_OPEN_FOR, RECEIPT_FILE,
};

fn store() -> (tempfile::TempDir, RuntimeStore) {
    let dir = tempfile::tempdir().unwrap();
    let store = RuntimeStore::new(dir.path().join("agent-runtimes"));
    (dir, store)
}

/// When a version that is inactive now has been so for long enough.
fn after_the_wait() -> DateTime<Utc> {
    Utc::now() + TimeDelta::days(8)
}

#[test]
fn versions_are_listed_in_semver_order_and_need_a_receipt() {
    let (_dir, store) = store();
    fake_install(&store, Cli::Claude, "2.1.9");
    fake_install(&store, Cli::Claude, "2.1.10");
    fake_install(&store, Cli::Claude, "2.1.300");
    // A folder without a receipt (an interrupted install or removal).
    std::fs::create_dir_all(store.cli_dir(Cli::Claude).join("2.1.400")).unwrap();
    // Not a version.
    std::fs::create_dir_all(store.cli_dir(Cli::Claude).join("latest")).unwrap();
    assert_eq!(
        store.installed_versions(Cli::Claude),
        vec!["2.1.9", "2.1.10", "2.1.300"]
    );
    assert!(store.executable(Cli::Claude, "2.1.400").is_none());
    assert!(store.receipt(Cli::Claude, "2.1.10").is_some());
    assert!(store.installed_versions(Cli::Codex).is_empty());
    assert!(store.version_dir(Cli::Claude, "../escape").is_none());
    assert!(store.receipt(Cli::Claude, "../escape").is_none());
}

#[test]
fn activating_keeps_the_previous_version_as_the_rollback_target() {
    let (_dir, store) = store();
    fake_install(&store, Cli::Codex, "0.179.0");
    fake_install(&store, Cli::Codex, "0.180.0");
    assert!(store.active(Cli::Codex).is_none());
    let first = store.activate(Cli::Codex, "0.179.0").unwrap();
    assert_eq!(first.previous, None);
    let second = store.activate(Cli::Codex, "0.180.0").unwrap();
    assert_eq!(
        second,
        ActivePointer {
            version: "0.180.0".to_owned(),
            previous: Some("0.179.0".to_owned()),
        }
    );
    // Activating the active version changes nothing.
    assert_eq!(store.activate(Cli::Codex, "0.180.0").unwrap(), second);
    let (version, program) = store.active_executable(Cli::Codex).unwrap();
    assert_eq!(version, "0.180.0");
    assert!(program.starts_with(store.cli_dir(Cli::Codex).join("0.180.0")));
    assert!(matches!(
        store.activate(Cli::Codex, "0.181.0"),
        Err(StoreError::NotInstalled { .. })
    ));
}

#[test]
fn a_failed_first_start_rolls_back() {
    let (_dir, store) = store();
    let cli = Cli::Claude;
    fake_install(&store, cli, "2.1.300");
    fake_install(&store, cli, "2.1.400");
    store.activate(cli, "2.1.300").unwrap();
    store.report_start_success(cli, "2.1.300").unwrap();
    store.activate(cli, "2.1.400").unwrap();

    // Not the active version: nothing happens.
    assert_eq!(
        store.report_start_failure(cli, "2.1.300").unwrap(),
        StartFailure::NotActive
    );
    assert_eq!(
        store.report_start_failure(cli, "2.1.400").unwrap(),
        StartFailure::RolledBack {
            from: "2.1.400".to_owned(),
            to: "2.1.300".to_owned(),
        }
    );
    assert_eq!(store.active(cli).unwrap().version, "2.1.300");
    assert_eq!(store.failed_versions(cli), vec!["2.1.400"]);
    let rollback = store.last_rollback(cli).unwrap();
    assert_eq!((rollback.from.as_str(), rollback.to.as_str()), ("2.1.400", "2.1.300"));
    // The failed version stays installed until GC; a running session may
    // still use it.
    assert!(store.executable(cli, "2.1.400").is_some());

    // Activating another version clears the advisory.
    fake_install(&store, cli, "2.1.401");
    store.activate(cli, "2.1.401").unwrap();
    assert!(store.last_rollback(cli).is_none());
}

#[test]
fn a_failure_after_a_successful_start_or_without_a_fallback_doesn_t_roll_back() {
    let (_dir, store) = store();
    let cli = Cli::Pi;
    fake_install(&store, cli, "1.10.0");
    store.activate(cli, "1.10.0").unwrap();
    assert_eq!(
        store.report_start_failure(cli, "1.10.0").unwrap(),
        StartFailure::NoFallback
    );
    assert_eq!(store.active(cli).unwrap().version, "1.10.0");

    fake_install(&store, cli, "1.11.0");
    store.activate(cli, "1.11.0").unwrap();
    store.report_start_success(cli, "1.11.0").unwrap();
    assert_eq!(
        store.report_start_failure(cli, "1.11.0").unwrap(),
        StartFailure::NotFirstStart
    );
    assert_eq!(store.active(cli).unwrap().version, "1.11.0");
    assert!(store.last_rollback(cli).is_none());
}

#[test]
fn gc_keeps_the_active_the_previous_and_the_in_use_versions() {
    let (_dir, store) = store();
    let cli = Cli::Codex;
    for version in ["0.170.0", "0.175.0", "0.178.0", "0.179.0", "0.180.0"] {
        fake_install(&store, cli, version);
    }
    store.activate(cli, "0.179.0").unwrap();
    store.activate(cli, "0.180.0").unwrap();
    // Leftovers of earlier work.
    let retired = store.cli_dir(cli).join(".retired-0.160.0-abc");
    std::fs::create_dir_all(retired.join("bin")).unwrap();
    let fresh_staging = store.cli_dir(cli).join(".staging-fresh");
    std::fs::create_dir_all(&fresh_staging).unwrap();
    let not_a_version = store.cli_dir(cli).join("notes");
    std::fs::create_dir_all(&not_a_version).unwrap();

    // The versions that were never active count from the first GC.
    let in_use = ["0.175.0".to_owned()];
    assert!(store.gc(cli, &in_use).unwrap().removed.is_empty());
    let report = store.gc_at(cli, &in_use, after_the_wait()).unwrap();
    assert_eq!(report.removed, vec!["0.170.0", "0.178.0"]);
    assert_eq!(report.kept, vec!["0.175.0", "0.179.0", "0.180.0"]);
    assert_eq!(
        store.installed_versions(cli),
        vec!["0.175.0", "0.179.0", "0.180.0"]
    );
    assert!(!retired.exists());
    // A staging folder of a running install is left alone.
    assert!(fresh_staging.exists());
    assert!(not_a_version.exists());
    assert_eq!(leftovers(&store, cli), vec![".staging-fresh"]);
    // Nothing installed: nothing to do.
    assert_eq!(store.gc(Cli::Pi, &[]).unwrap(), GcReport::default());
}

#[test]
fn uninstall_removes_every_copy_no_session_uses() {
    let (_dir, store) = store();
    let cli = Cli::Codex;
    assert!(!store.uninstall(cli).unwrap());
    for version in ["0.178.0", "0.179.0", "0.180.0"] {
        fake_install(&store, cli, version);
    }
    fake_install(&store, Cli::Pi, "1.10.0");
    store.activate(Cli::Pi, "1.10.0").unwrap();
    store.activate(cli, "0.179.0").unwrap();
    store.activate(cli, "0.180.0").unwrap();
    store.set_in_use(cli, &["0.179.0".to_owned()]);

    assert!(store.uninstall(cli).unwrap());
    assert!(store.active(cli).is_none());
    assert!(store.active_executable(cli).is_none());
    // The running session keeps its program; GC takes it later.
    assert_eq!(store.installed_versions(cli), vec!["0.179.0"]);
    store.set_in_use(cli, &[]);
    assert_eq!(
        store.gc_at(cli, &[], after_the_wait()).unwrap().removed,
        vec!["0.179.0"]
    );
    // Another CLI's copy is not touched.
    assert_eq!(store.active(Cli::Pi).unwrap().version, "1.10.0");
}

#[test]
fn gc_waits_a_week_after_a_version_stopped_being_active() {
    let (_dir, store) = store();
    let cli = Cli::Codex;
    for version in ["0.178.0", "0.179.0", "0.180.0"] {
        fake_install(&store, cli, version);
        store.activate(cli, version).unwrap();
    }
    let now = Utc::now();
    let removed = |at| store.gc_at(cli, &[], at).unwrap().removed;
    assert!(removed(now).is_empty());
    assert!(removed(now + TimeDelta::days(6)).is_empty());

    // Active again: its time is forgotten, the replaced one's recorded.
    store.activate(cli, "0.178.0").unwrap();
    let path = store.cli_dir(cli).join("state.json");
    let state: serde_json::Value = read_json(&path).unwrap().unwrap();
    assert!(state["inactiveSince"].get("0.178.0").is_none());
    assert!(state["inactiveSince"].get("0.180.0").is_some());

    // 0.180.0 is the rollback target now, 0.179.0 nothing.
    store.set_in_use(cli, &["0.179.0".to_owned()]);
    assert!(removed(now + TimeDelta::days(8)).is_empty());
    store.set_in_use(cli, &[]);
    assert_eq!(removed(now + TimeDelta::days(8)), vec!["0.179.0"]);
    assert_eq!(store.installed_versions(cli), vec!["0.178.0", "0.180.0"]);
}

#[test]
fn a_version_without_a_recorded_time_counts_from_the_first_gc() {
    let (_dir, store) = store();
    let cli = Cli::Claude;
    fake_install(&store, cli, "2.1.300");
    fake_install(&store, cli, "2.1.301");
    store.activate(cli, "2.1.301").unwrap();
    let first = Utc::now() + TimeDelta::days(30);
    let removed = |at| store.gc_at(cli, &[], at).unwrap().removed;
    assert!(removed(first).is_empty());
    assert!(removed(first + TimeDelta::days(7)).is_empty());
    assert_eq!(removed(first + TimeDelta::days(8)), vec!["2.1.300"]);
}

#[test]
fn uninstall_works_when_the_pointer_cant_be_read() {
    let (_dir, store) = store();
    let cli = Cli::Claude;
    fake_install(&store, cli, "2.1.300");
    std::fs::write(store.cli_dir(cli).join("active.json"), "{").unwrap();
    assert!(store.read_active(cli).is_err());
    assert!(store.uninstall(cli).unwrap());
    assert_eq!(store.read_active(cli).unwrap(), None);
    assert!(store.installed_versions(cli).is_empty());
}

#[test]
fn commit_renames_the_staged_tree_into_place_once() {
    let (_dir, store) = store();
    let cli = Cli::Pi;
    let body = "#!/bin/sh\n";
    let receipt = |version: &str, signature: SignatureState| Receipt {
        version: version.to_owned(),
        entry: "pi".to_owned(),
        sha256: "1".repeat(64),
        entry_sha256: sha256_bytes(body.as_bytes()),
        source: "fixture".to_owned(),
        platform: "linux-x64".to_owned(),
        signature,
        installed_at: Utc::now(),
    };
    let stage = |name: &str| {
        let tree = store.new_staging(cli).unwrap().join(name);
        write_executable(&tree.join("pi"), body);
        tree
    };
    let installed = store.cli_dir(cli).join("1.10.0");
    // A receipt-less folder in the way is moved aside.
    std::fs::create_dir_all(installed.join("junk")).unwrap();
    let tree = stage("tree");
    let verified = receipt("1.10.0", SignatureState::Verified);
    let committed = store
        .commit(cli, &tree, &verified, &Activation::Always)
        .unwrap();
    assert!(!committed.already_present);
    assert_eq!(committed.receipt, verified);
    assert!(!tree.exists());
    assert!(!installed.join("junk").exists());
    assert_eq!(store.active(cli).unwrap().version, "1.10.0");

    // The same version again (a concurrent install that finished second):
    // the copy in place is kept and its receipt reported, signature and
    // all.
    let again = stage("tree");
    let committed = store
        .commit(
            cli,
            &again,
            &receipt("1.10.0", SignatureState::Unchecked),
            &Activation::Always,
        )
        .unwrap();
    assert!(committed.already_present);
    assert_eq!(committed.receipt, verified);
    assert!(!again.exists());

    // A copy that changed since is replaced.
    std::fs::write(installed.join("pi"), "#!/bin/sh\necho changed\n").unwrap();
    let repair = stage("tree");
    let committed = store
        .commit(
            cli,
            &repair,
            &receipt("1.10.0", SignatureState::Unchecked),
            &Activation::Always,
        )
        .unwrap();
    assert!(!committed.already_present);
    assert_eq!(committed.receipt.signature, SignatureState::Unchecked);
    assert_eq!(std::fs::read_to_string(installed.join("pi")).unwrap(), body);

    // Adoption never replaces an active version.
    let adopted = stage("tree");
    store
        .commit(
            cli,
            &adopted,
            &receipt("1.9.0", SignatureState::Unchecked),
            &Activation::IfNoneActive,
        )
        .unwrap();
    assert_eq!(store.active(cli).unwrap().version, "1.10.0");
    assert_eq!(store.installed_versions(cli), vec!["1.9.0", "1.10.0"]);
}

#[test]
fn an_upgrade_commits_nothing_once_its_premise_is_gone() {
    let (_dir, store) = store();
    let cli = Cli::Claude;
    fake_install(&store, cli, "2.1.300");
    fake_install(&store, cli, "2.1.500");
    store.activate(cli, "2.1.300").unwrap();
    let body = "#!/bin/sh\n";
    let receipt = Receipt {
        version: "2.1.400".to_owned(),
        entry: "claude".to_owned(),
        sha256: "1".repeat(64),
        entry_sha256: sha256_bytes(body.as_bytes()),
        source: "fixture".to_owned(),
        platform: "linux-x64".to_owned(),
        signature: SignatureState::Unchecked,
        installed_at: Utc::now(),
    };
    let stage = || {
        let tree = store.new_staging(cli).unwrap().join("tree");
        write_executable(&tree.join("claude"), body);
        tree
    };
    let upgrade = Activation::Upgrade {
        from: "2.1.300".to_owned(),
    };

    // Another version became active meanwhile.
    store.activate(cli, "2.1.500").unwrap();
    let err = store
        .commit(cli, &stage(), &receipt, &upgrade)
        .unwrap_err();
    assert!(
        matches!(
            err,
            StoreError::Superseded {
                reason: HeldBackReason::ActiveChanged,
                ..
            }
        ),
        "{err}"
    );
    assert!(store.receipt(cli, "2.1.400").is_none());
    assert_eq!(store.active(cli).unwrap().version, "2.1.500");

    // Back on 2.1.300, but 2.1.400 failed meanwhile.
    store.activate(cli, "2.1.300").unwrap();
    store.record_failed(cli, "2.1.400").unwrap();
    let err = store
        .commit(cli, &stage(), &receipt, &upgrade)
        .unwrap_err();
    assert!(
        matches!(
            err,
            StoreError::Superseded {
                reason: HeldBackReason::FailedBefore,
                ..
            }
        ),
        "{err}"
    );
    assert!(store.receipt(cli, "2.1.400").is_none());
    assert_eq!(store.active(cli).unwrap().version, "2.1.300");
}

#[test]
fn a_state_file_that_cant_be_read_stops_activation_before_the_pointer_moves() {
    let (_dir, store) = store();
    let cli = Cli::Claude;
    fake_install(&store, cli, "2.1.300");
    fake_install(&store, cli, "2.1.400");
    store.activate(cli, "2.1.300").unwrap();
    std::fs::write(store.cli_dir(cli).join("state.json"), b"{not json").unwrap();
    assert!(matches!(
        store.activate(cli, "2.1.400"),
        Err(StoreError::Json { .. })
    ));
    assert!(matches!(
        store.report_start_failure(cli, "2.1.300"),
        Err(StoreError::Json { .. })
    ));
    assert_eq!(
        store.active(cli).unwrap(),
        ActivePointer {
            version: "2.1.300".to_owned(),
            previous: None,
        }
    );
}

#[test]
fn a_failed_write_never_leaves_the_pointer_half_switched() {
    let (_dir, store) = store();
    let cli = Cli::Claude;
    fake_install(&store, cli, "2.1.300");
    fake_install(&store, cli, "2.1.400");
    store.activate(cli, "2.1.300").unwrap();
    store.activate(cli, "2.1.400").unwrap();

    // The failure record can't be written: nothing moves.
    let refused = RefuseWrites::to("state.json");
    assert!(store.report_start_failure(cli, "2.1.400").is_err());
    drop(refused);
    assert_eq!(store.active(cli).unwrap().version, "2.1.400");
    assert!(store.failed_versions(cli).is_empty());

    // The record is written but the pointer can't be: the version is held
    // back, the pointer stays, and no rollback is claimed.
    let refused = RefuseWrites::to("active.json");
    assert!(store.report_start_failure(cli, "2.1.400").is_err());
    drop(refused);
    assert_eq!(store.active(cli).unwrap().version, "2.1.400");
    assert_eq!(store.failed_versions(cli), vec!["2.1.400"]);
    assert!(store.last_rollback(cli).is_none());

    // Once writes work it rolls back.
    assert_eq!(
        store.report_start_failure(cli, "2.1.400").unwrap(),
        StartFailure::RolledBack {
            from: "2.1.400".to_owned(),
            to: "2.1.300".to_owned(),
        }
    );
    assert!(store.last_rollback(cli).is_some());

    // Activating clears the rollback record first; when that write fails
    // the pointer stays.
    fake_install(&store, cli, "2.1.401");
    let refused = RefuseWrites::to("state.json");
    assert!(store.activate(cli, "2.1.401").is_err());
    drop(refused);
    assert_eq!(store.active(cli).unwrap().version, "2.1.300");
    assert!(store.last_rollback(cli).is_some());
}

#[test]
fn gc_deletes_nothing_when_the_pointer_cant_be_read() {
    let (_dir, store) = store();
    let cli = Cli::Codex;
    for version in ["0.179.0", "0.180.0"] {
        fake_install(&store, cli, version);
    }
    store.activate(cli, "0.180.0").unwrap();
    let pointer = store.cli_dir(cli).join("active.json");
    for (contents, json_error) in [
        (&b"{not json"[..], true),
        (&br#"{"version": "../0.179.0"}"#[..], false),
    ] {
        std::fs::write(&pointer, contents).unwrap();
        let err = store.gc(cli, &[]).unwrap_err();
        assert_eq!(matches!(err, StoreError::Json { .. }), json_error, "{err}");
        assert_eq!(store.installed_versions(cli), vec!["0.179.0", "0.180.0"]);
    }
}

#[test]
fn the_install_log_is_kept_until_an_install_succeeds() {
    let (_dir, store) = store();
    assert_eq!(store.last_install_log(Cli::Claude), None);
    store.record_install_log(Cli::Claude, Some("downloading\nfailed: checksum"));
    assert_eq!(
        store.last_install_log(Cli::Claude).as_deref(),
        Some("downloading\nfailed: checksum")
    );
    store.record_install_log(Cli::Claude, None);
    assert_eq!(store.last_install_log(Cli::Claude), None);
    // Clearing a log that isn't there is fine.
    store.record_install_log(Cli::Claude, None);
}

#[test]
fn first_seen_is_remembered() {
    let (_dir, store) = store();
    let early = Utc::now() - chrono::Duration::hours(30);
    let seen = store.first_seen(Cli::Codex, "0.180.0", early).unwrap();
    assert_eq!(seen, early);
    let again = store.first_seen(Cli::Codex, "0.180.0", Utc::now()).unwrap();
    assert_eq!(again, early);
}

#[test]
fn entries_never_leave_the_version_folder() {
    let dir = Path::new("/v");
    assert_eq!(
        join_relative(dir, "bin/codex"),
        Some(Path::new("/v").join("bin").join("codex"))
    );
    for bad in ["", "/bin/codex", "../codex", "bin/../../codex", "bin\\codex", "C:x", "a//b"] {
        assert_eq!(join_relative(dir, bad), None, "{bad:?}");
    }
}

#[test]
fn json_files_are_replaced_whole() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested").join("active.json");
    assert_eq!(read_json::<ActivePointer>(&path).unwrap(), None);
    let pointer = ActivePointer {
        version: "1.10.0".to_owned(),
        previous: None,
    };
    write_json(&path, &pointer).unwrap();
    assert_eq!(read_json::<ActivePointer>(&path).unwrap(), Some(pointer));
    // Only the file itself: no temporary left beside it.
    let names: Vec<String> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, vec!["active.json"]);
    std::fs::write(&path, b"{not json").unwrap();
    assert!(matches!(
        read_json::<ActivePointer>(&path),
        Err(StoreError::Json { .. })
    ));
}

#[test]
fn a_repair_never_deletes_the_old_copy_before_the_new_one_is_in_place() {
    let (_dir, store) = store();
    let cli = Cli::Pi;
    fake_install(&store, cli, "1.10.0");
    store.activate(cli, "1.10.0").unwrap();
    let installed = store.cli_dir(cli).join("1.10.0");
    let damaged = "#!/bin/sh\necho changed\n";
    std::fs::write(installed.join("pi"), damaged).unwrap();
    let body = script_body(&version_line(cli, "1.10.0"));
    let receipt = Receipt {
        version: "1.10.0".to_owned(),
        entry: "pi".to_owned(),
        sha256: "1".repeat(64),
        entry_sha256: sha256_bytes(body.as_bytes()),
        source: "fixture".to_owned(),
        platform: "linux-x64".to_owned(),
        signature: SignatureState::Unchecked,
        installed_at: Utc::now(),
    };
    let stage = || {
        let tree = store.new_staging(cli).unwrap().join("tree");
        write_executable(&tree.join("pi"), &body);
        tree
    };
    let moved_aside = || {
        std::fs::read_dir(store.cli_dir(cli))
            .unwrap()
            .flatten()
            .any(|entry| entry.file_name().to_string_lossy().starts_with(".aside-"))
    };

    // The rename that publishes the new copy fails: the old one is back.
    let refused = RefuseWrites::to("1.10.0");
    assert!(store
        .commit(cli, &stage(), &receipt, &Activation::Always)
        .is_err());
    drop(refused);
    assert_eq!(std::fs::read_to_string(installed.join("pi")).unwrap(), damaged);
    assert!(store.executable(cli, "1.10.0").is_some());
    assert_eq!(store.active(cli).unwrap().version, "1.10.0");
    assert!(!moved_aside());

    // An interruption between the two renames is finished by the next GC:
    // the folder goes back.
    let aside = store.cli_dir(cli).join(".aside-1.10.0-interrupted");
    std::fs::rename(&installed, &aside).unwrap();
    store.gc(cli, &[]).unwrap();
    assert!(store.executable(cli, "1.10.0").is_some());
    assert!(!moved_aside());

    // In use by a session: not replaced, and kept by GC.
    store.set_in_use(cli, &["1.10.0".to_owned()]);
    let err = store
        .commit(cli, &stage(), &receipt, &Activation::Always)
        .unwrap_err();
    assert!(matches!(err, StoreError::InUse { .. }), "{err}");
    assert_eq!(std::fs::read_to_string(installed.join("pi")).unwrap(), damaged);
    fake_install(&store, cli, "1.11.0");
    store.activate(cli, "1.11.0").unwrap();
    fake_install(&store, cli, "1.12.0");
    store.activate(cli, "1.12.0").unwrap();
    assert_eq!(
        store.gc_at(cli, &[], after_the_wait()).unwrap().kept,
        vec!["1.10.0", "1.11.0", "1.12.0"]
    );

    // Once unused, the repair goes through.
    store.set_in_use(cli, &[]);
    let committed = store
        .commit(cli, &stage(), &receipt, &Activation::Always)
        .unwrap();
    assert!(!committed.already_present);
    assert_eq!(std::fs::read_to_string(installed.join("pi")).unwrap(), body);
    assert!(!moved_aside());
}

/// Windows, while an antivirus reads the new copy: the whole commit is
/// repeated, so the copy it replaces is back in place between the tries.
#[tokio::test(start_paused = true)]
async fn a_commit_another_program_holds_up_is_tried_again() {
    let (_dir, store) = store();
    let cli = Cli::Pi;
    fake_install(&store, cli, "1.10.0");
    store.activate(cli, "1.10.0").unwrap();
    let installed = store.cli_dir(cli).join("1.10.0").join("pi");
    std::fs::write(&installed, "damaged").unwrap();
    let body = script_body(&version_line(cli, "1.10.0"));
    let receipt = Receipt {
        version: "1.10.0".to_owned(),
        entry: "pi".to_owned(),
        sha256: "1".repeat(64),
        entry_sha256: sha256_bytes(body.as_bytes()),
        source: "fixture".to_owned(),
        platform: "linux-x64".to_owned(),
        signature: SignatureState::Unchecked,
        installed_at: Utc::now(),
    };
    let tree = store.new_staging(cli).unwrap().join("tree");
    write_executable(&tree.join("pi"), &body);

    // Held for longer than it is waited for.
    HELD_OPEN_FOR.with(|tries| tries.set(100));
    let err = store
        .commit_patiently(cli, &tree, &receipt, &Activation::Always)
        .await
        .unwrap_err();
    assert!(matches!(err, StoreError::Io { .. }), "{err}");
    assert_eq!(HELD_OPEN_FOR.with(|tries| tries.replace(2)), 89);
    assert_eq!(std::fs::read_to_string(&installed).unwrap(), "damaged");

    // Two tries fail, the third goes through.
    let committed = store
        .commit_patiently(cli, &tree, &receipt, &Activation::Always)
        .await
        .unwrap();
    assert!(!committed.already_present);
    assert_eq!(std::fs::read_to_string(&installed).unwrap(), body);
    assert_eq!(store.active(cli).unwrap().version, "1.10.0");
}

#[test]
fn an_unreadable_receipt_is_an_error_and_leaves_the_copy_alone() {
    let (_dir, store) = store();
    let cli = Cli::Pi;
    let program = fake_install(&store, cli, "1.10.0");
    store.activate(cli, "1.10.0").unwrap();
    let receipt_path = store.cli_dir(cli).join("1.10.0").join(RECEIPT_FILE);
    let receipt: Receipt = read_json(&receipt_path).unwrap().unwrap();
    let saved = std::fs::read(&receipt_path).unwrap();
    let body = std::fs::read(&program).unwrap();
    // Reading fails for a reason other than absence (a folder where the
    // file should be stands in for a permission error, also as root).
    std::fs::remove_file(&receipt_path).unwrap();
    std::fs::create_dir(&receipt_path).unwrap();

    assert!(matches!(
        store.installed_copy(cli, "1.10.0"),
        Err(Unusable::Unreadable(_))
    ));
    let tree = store.new_staging(cli).unwrap().join("tree");
    write_executable(&tree.join("pi"), "#!/bin/sh\necho replaced\n");
    let err = store
        .commit(cli, &tree, &receipt, &Activation::Always)
        .unwrap_err();
    assert!(matches!(err, StoreError::Io { .. }), "{err}");
    assert_eq!(std::fs::read(&program).unwrap(), body);
    assert!(receipt_path.is_dir());
    assert!(!leftovers(&store, cli).iter().any(|name| name.starts_with(".aside-")));

    // Readable again: the same copy, intact and still active.
    std::fs::remove_dir(&receipt_path).unwrap();
    std::fs::write(&receipt_path, saved).unwrap();
    assert!(matches!(store.installed_copy(cli, "1.10.0"), Ok(Some(_))));
    assert_eq!(store.active(cli).unwrap().version, "1.10.0");
}

#[cfg(unix)]
#[test]
fn a_checked_copy_that_lost_its_execute_bit_is_not_used() {
    use std::os::unix::fs::PermissionsExt;

    let (_dir, store) = store();
    let cli = Cli::Pi;
    fake_install(&store, cli, "1.10.0");
    let (receipt, program) = store.installed_copy(cli, "1.10.0").unwrap().unwrap();
    let copy = CheckedCopy {
        identity: file_identity(&program).unwrap(),
        receipt,
        program,
    };
    std::fs::set_permissions(&copy.program, std::fs::Permissions::from_mode(0o644)).unwrap();
    assert!(store
        .use_checked(cli, &copy, Some(&Activation::Always))
        .unwrap()
        .is_none());
    assert!(store.active(cli).is_none());

    // Unchanged: used and activated.
    std::fs::set_permissions(&copy.program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let copy = CheckedCopy {
        identity: file_identity(&copy.program).unwrap(),
        ..copy
    };
    let used = store
        .use_checked(cli, &copy, Some(&Activation::Always))
        .unwrap();
    assert_eq!(used, Some(copy.receipt.clone()));
    assert_eq!(store.active(cli).unwrap().version, "1.10.0");
}
