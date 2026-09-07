use assert_cmd::Command;
use serde_json::Value;
use std::fs;
use std::thread;
use std::time::Duration;
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

fn record_paths(root: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut records: Vec<_> = fs::read_dir(root)
        .unwrap()
        .map(|entry| entry.unwrap().path().join("record.json"))
        .filter(|path| path.is_file())
        .collect();
    records.sort();
    records
}

/// A hook argv that exists on this platform, succeeds, and does nothing else.
///
/// Hooks are executed directly rather than through a shell, so the program has
/// to be a real one: `/bin/echo` is not on a Windows box, and `echo` there is
/// a `cmd` builtin rather than an executable.
fn echo_hook(word: &str) -> String {
    if cfg!(windows) {
        format!("[\"cmd\",\"/c\",\"echo\",\"{word}\"]")
    } else {
        format!("[\"/bin/echo\",\"{word}\"]")
    }
}

#[test]
fn named_backup_has_descriptor_and_supports_remapping_and_audit() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("source")).unwrap();
    fs::create_dir(dir.path().join("backups")).unwrap();
    fs::create_dir(dir.path().join("remote")).unwrap();
    fs::write(dir.path().join("source/file.txt"), b"backup payload\n").unwrap();

    let pre = echo_hook("before");
    let post = echo_hook("after");
    let output = xc()
        .current_dir(dir.path())
        .args([
            "backup",
            "source",
            "backups",
            "--label",
            "nightly",
            "--pre-hook",
            &pre,
            "--post-hook",
            &post,
            "--allow-hook-mutation",
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let descriptor: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(descriptor["schema_version"], "xc.backup.v1");
    assert_eq!(descriptor["creation_result"], "complete");
    assert_eq!(descriptor["manifest_status"], "embedded");
    assert_eq!(descriptor["snapshot_cleanup"], "not-applicable");
    assert_eq!(descriptor["label"], "nightly");
    assert_eq!(descriptor["pre_hook"]["status"], "success");
    assert_eq!(descriptor["post_hook"]["status"], "success");
    assert!(descriptor.get("password").is_none());

    let record = record_paths(&dir.path().join("backups")).pop().unwrap();
    let restore = dir.path().join("restore");
    xc().current_dir(dir.path())
        .args([
            "restore",
            record.to_str().unwrap(),
            restore.to_str().unwrap(),
            "--map",
            "source=renamed",
            "--require-verified",
        ])
        .assert()
        .success();
    assert_eq!(
        fs::read(restore.join("renamed/file.txt")).unwrap(),
        b"backup payload\n"
    );

    xc().current_dir(dir.path())
        .args(["backup", "verify", record.to_str().unwrap()])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["backup", "drill", record.to_str().unwrap()])
        .assert()
        .success();
    assert!(record.with_file_name("results.jsonl").is_file());
}

#[test]
fn backup_hooks_require_explicit_mutation_permission() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("source")).unwrap();
    fs::create_dir(dir.path().join("backups")).unwrap();
    fs::write(dir.path().join("source/file"), b"payload").unwrap();

    xc().current_dir(dir.path())
        .args([
            "backup",
            "source",
            "backups",
            "--pre-hook",
            "[\"/bin/true\"]",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("--allow-hook-mutation"));
    assert!(record_paths(&dir.path().join("backups")).is_empty());
}

#[test]
fn incremental_restore_reconstructs_changes_and_retains_parent() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("source")).unwrap();
    fs::create_dir(dir.path().join("backups")).unwrap();
    fs::create_dir(dir.path().join("remote")).unwrap();
    fs::write(dir.path().join("source/changed.txt"), b"old\n").unwrap();
    fs::write(dir.path().join("source/deleted.txt"), b"remove\n").unwrap();

    xc().current_dir(dir.path())
        .args(["backup", "source", "backups"])
        .assert()
        .success();
    let base = record_paths(&dir.path().join("backups")).pop().unwrap();
    fs::write(dir.path().join("source/changed.txt"), b"new\n").unwrap();
    fs::remove_file(dir.path().join("source/deleted.txt")).unwrap();
    fs::write(dir.path().join("source/added.txt"), b"added\n").unwrap();

    xc().current_dir(dir.path())
        .args([
            "backup",
            "--incremental",
            base.to_str().unwrap(),
            "source",
            "backups",
        ])
        .assert()
        .success();
    let records = record_paths(&dir.path().join("backups"));
    assert_eq!(records.len(), 2);
    // The delta is "the record that is not the base", rather than the second
    // one in sorted order. A record id is `<seconds>-<nanos>-<pid>`, and on a
    // platform whose clock ticks coarsely -- Windows updates the system time
    // about every 15 ms -- two back-to-back backups can share both the seconds
    // and the nanos, leaving the pid to decide the sort. The pid is not
    // chronological, so indexing picked the base about a third of the time
    // under wine.
    let delta_path = records
        .iter()
        .find(|path| path.as_path() != base.as_path())
        .expect("a record that is not the base");
    let delta: Value = serde_json::from_slice(&fs::read(delta_path).unwrap()).unwrap();
    assert_eq!(delta["incremental"], true);
    assert_eq!(delta["parent_archive_sha256"].as_str().unwrap().len(), 64);
    assert!(
        delta["deleted"]
            .as_array()
            .unwrap()
            .iter()
            .any(|path| path == "source/deleted.txt")
    );

    let restore = dir.path().join("restore");
    xc().current_dir(dir.path())
        .args([
            "restore",
            delta_path.to_str().unwrap(),
            restore.to_str().unwrap(),
            "--require-verified",
        ])
        .assert()
        .success();
    assert_eq!(
        fs::read(restore.join("source/changed.txt")).unwrap(),
        b"new\n"
    );
    assert_eq!(
        fs::read(restore.join("source/added.txt")).unwrap(),
        b"added\n"
    );
    assert!(!restore.join("source/deleted.txt").exists());

    xc().current_dir(dir.path())
        .args([
            "backup",
            "push",
            delta_path.to_str().unwrap(),
            &format!("file://{}", dir.path().join("remote").display()),
        ])
        .assert()
        .success();
    let remote_record = record_paths(&dir.path().join("remote")).pop().unwrap();
    let remote_restore = dir.path().join("remote-restore");
    xc().current_dir(dir.path())
        .args([
            "restore",
            remote_record.to_str().unwrap(),
            remote_restore.to_str().unwrap(),
            "--require-verified",
        ])
        .assert()
        .success();
    assert_eq!(
        fs::read(remote_restore.join("source/changed.txt")).unwrap(),
        b"new\n"
    );
    assert!(!remote_restore.join("source/deleted.txt").exists());

    let reconcile = xc()
        .current_dir(dir.path())
        .args([
            "backup",
            "reconcile",
            "backups",
            &format!("file://{}", dir.path().join("remote").display()),
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let reconcile: Value = serde_json::from_slice(&reconcile).unwrap();
    assert_eq!(reconcile["missing_local"].as_array().unwrap().len(), 0);
    assert_eq!(reconcile["missing_remote"].as_array().unwrap().len(), 0);
    assert_eq!(reconcile["divergent"].as_array().unwrap().len(), 0);

    let prune = xc()
        .current_dir(dir.path())
        .args([
            "backup",
            "prune",
            "backups",
            "--keep-last",
            "1",
            "--dry-run",
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let prune: Value = serde_json::from_slice(&prune).unwrap();
    assert_eq!(prune["remove"].as_array().unwrap().len(), 0);
}

#[test]
#[cfg_attr(
    target_os = "macos",
    ignore = "requires a live APFS snapshot-capable test volume and may invoke tmutil"
)]
fn required_snapshot_is_capability_gated_and_never_falls_back_silently() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("source")).unwrap();
    fs::create_dir(dir.path().join("backups")).unwrap();
    fs::write(dir.path().join("source/file"), b"data").unwrap();
    let output = xc()
        .current_dir(dir.path())
        .args(["backup", "source", "backups", "--snapshot=required"])
        .output()
        .unwrap();
    if output.status.success() {
        let record = record_paths(&dir.path().join("backups")).pop().unwrap();
        let descriptor: Value = serde_json::from_slice(&fs::read(record).unwrap()).unwrap();
        assert!(
            descriptor["snapshot"]
                .as_str()
                .unwrap()
                .starts_with("apfs-")
        );
        assert_eq!(descriptor["snapshot_cleanup"], "success");
    } else {
        assert!(record_paths(&dir.path().join("backups")).is_empty());
    }
}

#[test]
fn file_transport_push_publishes_an_atomic_record() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("source")).unwrap();
    fs::create_dir(dir.path().join("backups")).unwrap();
    fs::create_dir(dir.path().join("remote")).unwrap();
    fs::write(dir.path().join("source/file"), b"remote payload").unwrap();
    xc().current_dir(dir.path())
        .args(["backup", "source", "backups"])
        .assert()
        .success();
    let record = record_paths(&dir.path().join("backups")).pop().unwrap();
    let output = xc()
        .current_dir(dir.path())
        .args([
            "backup",
            "push",
            record.to_str().unwrap(),
            &format!("file://{}", dir.path().join("remote").display()),
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let result: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(result["status"], "committed");
    let remote_records = record_paths(&dir.path().join("remote"));
    assert_eq!(remote_records.len(), 1);
    assert!(!dir.path().join("remote/.xc-upload").exists());
}

#[test]
fn file_transport_reconcile_ignores_failed_upload_staging_directories() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("source")).unwrap();
    fs::create_dir(dir.path().join("backups")).unwrap();
    fs::create_dir(dir.path().join("remote")).unwrap();
    fs::write(dir.path().join("source/file"), b"payload").unwrap();
    xc().current_dir(dir.path())
        .args(["backup", "source", "backups"])
        .assert()
        .success();
    let record = record_paths(&dir.path().join("backups")).pop().unwrap();
    let staged = dir.path().join("remote/.xc-upload-stale");
    fs::create_dir(&staged).unwrap();
    fs::copy(&record, staged.join("record.json")).unwrap();

    let output = xc()
        .current_dir(dir.path())
        .args([
            "backup",
            "reconcile",
            "backups",
            &format!("file://{}", dir.path().join("remote").display()),
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let report: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(report["missing_remote"].as_array().unwrap().len(), 1);
    assert_eq!(report["missing_local"].as_array().unwrap().len(), 0);
}

#[test]
fn content_addressed_store_validates_restore_gc_and_migration() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("source")).unwrap();
    fs::create_dir(dir.path().join("backups")).unwrap();
    fs::write(dir.path().join("source/file"), b"deduplicated payload").unwrap();
    xc().current_dir(dir.path())
        .args(["backup", "source", "backups"])
        .assert()
        .success();
    let backup = record_paths(&dir.path().join("backups")).pop().unwrap();
    let store = dir.path().join("store");
    let result = xc()
        .current_dir(dir.path())
        .args([
            "backup",
            "store",
            backup.to_str().unwrap(),
            store.to_str().unwrap(),
            "--chunk-size",
            "4096",
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let result: Value = serde_json::from_slice(&result).unwrap();
    assert_eq!(result["status"], "committed");
    assert_eq!(fs::read(store.join("store.json")).unwrap()[0], b'{');

    let store_record = record_paths(&store.join("records")).pop().unwrap();
    let restored = dir.path().join("store-restore");
    xc().current_dir(dir.path())
        .args([
            "backup",
            "store-restore",
            store_record.to_str().unwrap(),
            store.to_str().unwrap(),
            restored.to_str().unwrap(),
            "--require-verified",
        ])
        .assert()
        .success();
    assert_eq!(
        fs::read(restored.join("source/file")).unwrap(),
        b"deduplicated payload"
    );

    let fake_object = store.join("objects").join("0".repeat(64));
    fs::write(&fake_object, b"unreferenced").unwrap();
    let gc = xc()
        .current_dir(dir.path())
        .args(["backup", "store-gc", store.to_str().unwrap(), "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let gc: Value = serde_json::from_slice(&gc).unwrap();
    assert_eq!(gc["removed"].as_array().unwrap().len(), 1);
    assert!(!fake_object.exists());

    let compact = xc()
        .current_dir(dir.path())
        .args(["backup", "store-compact", store.to_str().unwrap(), "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let compact: Value = serde_json::from_slice(&compact).unwrap();
    assert_eq!(compact["status"], "committed");
    let compacted_header: Value =
        serde_json::from_slice(&fs::read(store.join("store.json")).unwrap()).unwrap();
    assert_eq!(compacted_header["storage"], "pack");
    assert!(store.join("packs").is_dir());

    let compacted_restore = dir.path().join("compacted-restore");
    xc().current_dir(dir.path())
        .args([
            "backup",
            "store-restore",
            store_record.to_str().unwrap(),
            store.to_str().unwrap(),
            compacted_restore.to_str().unwrap(),
            "--require-verified",
        ])
        .assert()
        .success();
    assert_eq!(
        fs::read(compacted_restore.join("source/file")).unwrap(),
        b"deduplicated payload"
    );

    let key = dir.path().join("store.key");
    fs::write(&key, b"first store encryption key").unwrap();
    let encrypted = dir.path().join("encrypted-store");
    xc().current_dir(dir.path())
        .args([
            "backup",
            "store-migrate",
            store.to_str().unwrap(),
            encrypted.to_str().unwrap(),
            "--chunk-size",
            "4096",
            "--key-file",
            key.to_str().unwrap(),
        ])
        .assert()
        .success();
    let header: Value =
        serde_json::from_slice(&fs::read(encrypted.join("store.json")).unwrap()).unwrap();
    assert_eq!(header["encryption"], "aes-256-gcm");
    let encrypted_record = record_paths(&encrypted.join("records")).pop().unwrap();
    let encrypted_restore = dir.path().join("encrypted-restore");
    xc().current_dir(dir.path())
        .args([
            "backup",
            "store-restore",
            encrypted_record.to_str().unwrap(),
            encrypted.to_str().unwrap(),
            encrypted_restore.to_str().unwrap(),
            "--key-file",
            key.to_str().unwrap(),
        ])
        .assert()
        .success();
    assert_eq!(
        fs::read(encrypted_restore.join("source/file")).unwrap(),
        b"deduplicated payload"
    );

    let encrypted_compact = xc()
        .current_dir(dir.path())
        .args([
            "backup",
            "store-compact",
            encrypted.to_str().unwrap(),
            "--key-file",
            key.to_str().unwrap(),
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let encrypted_compact: Value = serde_json::from_slice(&encrypted_compact).unwrap();
    assert_eq!(encrypted_compact["status"], "committed");
    let encrypted_header: Value =
        serde_json::from_slice(&fs::read(encrypted.join("store.json")).unwrap()).unwrap();
    assert_eq!(encrypted_header["storage"], "pack");
    let encrypted_packed_restore = dir.path().join("encrypted-packed-restore");
    xc().current_dir(dir.path())
        .args([
            "backup",
            "store-restore",
            encrypted_record.to_str().unwrap(),
            encrypted.to_str().unwrap(),
            encrypted_packed_restore.to_str().unwrap(),
            "--key-file",
            key.to_str().unwrap(),
        ])
        .assert()
        .success();
    assert_eq!(
        fs::read(encrypted_packed_restore.join("source/file")).unwrap(),
        b"deduplicated payload"
    );

    let wrong_key = dir.path().join("wrong.key");
    fs::write(&wrong_key, b"wrong encryption key").unwrap();
    let wrong_restore = dir.path().join("wrong-restore");
    xc().current_dir(dir.path())
        .args([
            "backup",
            "store-restore",
            encrypted_record.to_str().unwrap(),
            encrypted.to_str().unwrap(),
            wrong_restore.to_str().unwrap(),
            "--key-file",
            wrong_key.to_str().unwrap(),
        ])
        .assert()
        .failure();
    assert!(!wrong_restore.exists());

    let rotated_key = dir.path().join("rotated.key");
    fs::write(&rotated_key, b"rotated store encryption key").unwrap();
    let rotated = dir.path().join("rotated-store");
    xc().current_dir(dir.path())
        .args([
            "backup",
            "store-migrate",
            encrypted.to_str().unwrap(),
            rotated.to_str().unwrap(),
            "--source-key-file",
            key.to_str().unwrap(),
            "--key-file",
            rotated_key.to_str().unwrap(),
        ])
        .assert()
        .success();
    let rotated_record = record_paths(&rotated.join("records")).pop().unwrap();
    let rotated_restore = dir.path().join("rotated-restore");
    xc().current_dir(dir.path())
        .args([
            "backup",
            "store-restore",
            rotated_record.to_str().unwrap(),
            rotated.to_str().unwrap(),
            rotated_restore.to_str().unwrap(),
            "--key-file",
            rotated_key.to_str().unwrap(),
        ])
        .assert()
        .success();
    assert_eq!(
        fs::read(rotated_restore.join("source/file")).unwrap(),
        b"deduplicated payload"
    );

    let pack = fs::read_dir(store.join("packs"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("bin"))
        .unwrap();
    let mut pack_bytes = fs::read(&pack).unwrap();
    pack_bytes[0] ^= 0xff;
    fs::write(&pack, pack_bytes).unwrap();
    let corrupt_restore = dir.path().join("corrupt-restore");
    xc().current_dir(dir.path())
        .args([
            "backup",
            "store-restore",
            store_record.to_str().unwrap(),
            store.to_str().unwrap(),
            corrupt_restore.to_str().unwrap(),
        ])
        .assert()
        .failure();
    assert!(!corrupt_restore.exists());
}

#[test]
fn prune_dry_run_keeps_incremental_parent_and_removes_unrelated_record() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("source")).unwrap();
    fs::create_dir(dir.path().join("backups")).unwrap();
    fs::write(dir.path().join("source/file"), b"base").unwrap();
    xc().current_dir(dir.path())
        .args(["backup", "source", "backups"])
        .assert()
        .success();
    let base = record_paths(&dir.path().join("backups"))[0].clone();

    thread::sleep(Duration::from_secs(1));
    fs::write(dir.path().join("source/file"), b"middle").unwrap();
    xc().current_dir(dir.path())
        .args(["backup", "source", "backups"])
        .assert()
        .success();

    thread::sleep(Duration::from_secs(1));
    fs::write(dir.path().join("source/file"), b"delta").unwrap();
    xc().current_dir(dir.path())
        .args([
            "backup",
            "--incremental",
            base.to_str().unwrap(),
            "source",
            "backups",
        ])
        .assert()
        .success();
    let records = record_paths(&dir.path().join("backups"));
    assert_eq!(records.len(), 3);
    let middle = records
        .iter()
        .find(|record| {
            *record != &base && {
                let descriptor: Value = serde_json::from_slice(&fs::read(record).unwrap()).unwrap();
                descriptor["incremental"] != true
            }
        })
        .unwrap()
        .clone();
    let delta = records
        .iter()
        .find(|record| {
            let descriptor: Value = serde_json::from_slice(&fs::read(record).unwrap()).unwrap();
            descriptor["incremental"] == true
        })
        .unwrap()
        .clone();

    let preview = xc()
        .current_dir(dir.path())
        .args([
            "backup",
            "prune",
            "backups",
            "--keep-last",
            "1",
            "--dry-run",
            "--json",
        ])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let preview: Value = serde_json::from_slice(&preview).unwrap();
    assert_eq!(preview["dry_run"], true);
    assert_eq!(preview["remove"].as_array().unwrap().len(), 1);
    assert_eq!(
        preview["remove"][0],
        serde_json::from_slice::<Value>(&fs::read(&middle).unwrap()).unwrap()["record_id"]
    );
    assert!(middle.parent().unwrap().exists());

    xc().current_dir(dir.path())
        .args(["backup", "prune", "backups", "--keep-last", "1"])
        .assert()
        .success();
    assert!(!middle.parent().unwrap().exists());
    assert!(base.parent().unwrap().exists());
    assert!(delta.parent().unwrap().exists());
}

#[test]
fn catalog_find_reports_present_deleted_and_absent_paths() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("source")).unwrap();
    fs::create_dir(dir.path().join("backups")).unwrap();
    fs::write(dir.path().join("source/keep.txt"), b"keep").unwrap();
    fs::write(dir.path().join("source/gone.txt"), b"gone").unwrap();
    xc().current_dir(dir.path())
        .args(["backup", "source", "backups"])
        .assert()
        .success();
    let base = record_paths(&dir.path().join("backups")).pop().unwrap();
    fs::remove_file(dir.path().join("source/gone.txt")).unwrap();
    fs::write(dir.path().join("source/keep.txt"), b"changed").unwrap();
    xc().current_dir(dir.path())
        .args([
            "backup",
            "--incremental",
            base.to_str().unwrap(),
            "source",
            "backups",
        ])
        .assert()
        .success();

    let output = xc()
        .current_dir(dir.path())
        .args(["backup", "find", "backups", "gone.txt", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let result: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(result["schema_version"], "xc.backup.find.v1");
    let states: Vec<_> = result["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|record| record["state"].as_str().unwrap())
        .collect();
    assert!(states.contains(&"present"));
    assert!(states.contains(&"deleted"));

    let output = xc()
        .current_dir(dir.path())
        .args(["backup", "find", "backups", "does-not-exist", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let result: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(result["status"], "absent");
    assert!(result["records"].as_array().unwrap().is_empty());
}

#[test]
fn verify_and_drill_append_audit_results_without_rewriting_history() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("source")).unwrap();
    fs::create_dir(dir.path().join("backups")).unwrap();
    fs::write(dir.path().join("source/file"), b"audit me").unwrap();
    xc().current_dir(dir.path())
        .args(["backup", "source", "backups"])
        .assert()
        .success();
    let record = record_paths(&dir.path().join("backups")).pop().unwrap();
    let results = record.with_file_name("results.jsonl");

    for operation in ["verify", "verify", "drill", "drill"] {
        xc().current_dir(dir.path())
            .args(["backup", operation, record.to_str().unwrap(), "--json"])
            .assert()
            .success();
    }

    let lines: Vec<_> = fs::read_to_string(&results)
        .unwrap()
        .lines()
        .map(str::to_owned)
        .collect();
    assert_eq!(lines.len(), 4);
    let entries: Vec<Value> = lines
        .iter()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry["operation"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["verify", "verify", "drill", "drill"]
    );
    assert!(entries.iter().all(|entry| entry["status"] == "healthy"));
}

#[test]
fn break_lock_refuses_a_live_backup_owner() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("backups");
    fs::create_dir(&root).unwrap();
    fs::write(
        root.join(".xc-backup.lock"),
        format!("pid={} created_at=0\n", std::process::id()),
    )
    .unwrap();

    xc().current_dir(dir.path())
        .args([
            "backup",
            "prune",
            "backups",
            "--keep-last",
            "1",
            "--break-lock",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("live process"));
    assert!(root.join(".xc-backup.lock").is_file());
}
