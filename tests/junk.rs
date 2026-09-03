//! U12: junk you never wanted.
//!
//! Packing leaves the fixed OS-junk list out by default (with `--include-junk`
//! as the escape hatch); restoring keeps everything and says what it kept
//! (with `--no-junk` as the opt-out); `backup` never filters.

use assert_cmd::Command;
use serde_json::Value;
use std::fs;
use std::path::Path;
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

/// A tree holding every junk kind plus real content.
fn seed(dir: &Path) {
    let tree = dir.join("tree");
    fs::create_dir(&tree).unwrap();
    fs::write(tree.join("keep.txt"), "keep\n").unwrap();
    fs::write(tree.join(".DS_Store"), "junk\n").unwrap();
    fs::write(tree.join("._keep.txt"), "junk\n").unwrap();
    fs::write(tree.join("Thumbs.db"), "junk\n").unwrap();
    fs::write(tree.join("desktop.ini"), "junk\n").unwrap();
    let sub = tree.join("sub");
    fs::create_dir(&sub).unwrap();
    fs::write(sub.join("nested.txt"), "nested\n").unwrap();
    fs::write(sub.join(".DS_Store"), "junk\n").unwrap();
    let mac = tree.join("__MACOSX");
    fs::create_dir(&mac).unwrap();
    fs::write(mac.join("._keep.txt"), "junk\n").unwrap();
    fs::write(mac.join("real.txt"), "junk\n").unwrap();
}

/// Pack leaves every junk kind out and the receipt says what it left.
#[test]
fn pack_filters_os_junk_by_default() {
    let dir = tempdir().unwrap();
    seed(dir.path());

    let asserted = xc()
        .current_dir(dir.path())
        .args(["pack", "tree", "--output", "out.tar.zst"])
        .assert()
        .success();
    let stderr = String::from_utf8_lossy(&asserted.get_output().stderr).to_string();
    assert!(stderr.contains("left out"), "{stderr}");
    assert!(stderr.contains("--include-junk"), "{stderr}");

    let list = xc()
        .current_dir(dir.path())
        .args(["list", "out.tar.zst"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let list = String::from_utf8(list).unwrap();
    assert!(list.contains("tree/keep.txt"), "{list}");
    assert!(list.contains("tree/sub/nested.txt"), "{list}");
    for junk in [
        ".DS_Store",
        "._keep.txt",
        "Thumbs.db",
        "desktop.ini",
        "__MACOSX",
    ] {
        assert!(!list.contains(junk), "junk restored: {junk}\n{list}");
    }
}

/// One junk file reads exactly like the acceptance line.
#[test]
fn pack_receipt_names_a_lone_sample() {
    let dir = tempdir().unwrap();
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).unwrap();
    fs::write(tree.join("a.txt"), "a\n").unwrap();
    fs::write(tree.join(".DS_Store"), "junk\n").unwrap();

    let asserted = xc()
        .current_dir(dir.path())
        .args(["pack", "tree", "--output", "out.tar.zst"])
        .assert()
        .success();
    let stderr = String::from_utf8_lossy(&asserted.get_output().stderr).to_string();
    assert!(
        stderr.contains("left out 1 .DS_Store (--include-junk keeps them)"),
        "{stderr}"
    );
}

/// `--include-junk` restores the old behavior, silently.
#[test]
fn pack_include_junk_keeps_everything() {
    let dir = tempdir().unwrap();
    seed(dir.path());

    let asserted = xc()
        .current_dir(dir.path())
        .args(["pack", "tree", "--output", "out.tar.zst", "--include-junk"])
        .assert()
        .success();
    let stderr = String::from_utf8_lossy(&asserted.get_output().stderr).to_string();
    assert!(!stderr.contains("left out"), "{stderr}");

    let list = xc()
        .current_dir(dir.path())
        .args(["list", "out.tar.zst"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let list = String::from_utf8(list).unwrap();
    assert!(list.contains("tree/.DS_Store"), "{list}");
    assert!(list.contains("tree/__MACOSX/._keep.txt"), "{list}");
}

/// A pack of nothing but junk is an error naming the filter, not an
/// empty archive.
#[test]
fn pack_only_junk_errors_naming_filter() {
    let dir = tempdir().unwrap();
    let tree = dir.path().join("tree");
    fs::create_dir(&tree).unwrap();
    fs::write(tree.join(".DS_Store"), "junk\n").unwrap();

    let asserted = xc()
        .current_dir(dir.path())
        .args(["pack", "tree", "--output", "out.tar.zst"])
        .assert()
        .failure();
    assert_eq!(asserted.get_output().status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&asserted.get_output().stderr).to_string();
    assert!(stderr.contains("OS-junk filter"), "{stderr}");
    assert!(stderr.contains("--include-junk"), "{stderr}");
    assert!(!dir.path().join("out.tar.zst").exists());
}

/// Project decisions are never junk: `.git` and `node_modules` archive.
#[test]
fn pack_project_decisions_untouched() {
    let dir = tempdir().unwrap();
    let tree = dir.path().join("tree");
    fs::create_dir_all(tree.join(".git")).unwrap();
    fs::create_dir_all(tree.join("node_modules/pkg")).unwrap();
    fs::write(tree.join(".git/config"), "git\n").unwrap();
    fs::write(tree.join("node_modules/pkg/index.js"), "js\n").unwrap();
    fs::write(tree.join("code.rs"), "rs\n").unwrap();

    let asserted = xc()
        .current_dir(dir.path())
        .args(["pack", "tree", "--output", "out.tar.zst"])
        .assert()
        .success();
    let stderr = String::from_utf8_lossy(&asserted.get_output().stderr).to_string();
    assert!(!stderr.contains("left out"), "{stderr}");

    let list = xc()
        .current_dir(dir.path())
        .args(["list", "out.tar.zst"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let list = String::from_utf8(list).unwrap();
    assert!(list.contains("tree/.git/config"), "{list}");
    assert!(list.contains("tree/node_modules/pkg/index.js"), "{list}");
}

/// `backup` never applies the filter (S23): a backup of junk restores junk.
#[test]
fn backup_never_filters() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("source")).unwrap();
    fs::create_dir(dir.path().join("backups")).unwrap();
    fs::write(dir.path().join("source/file.txt"), "data\n").unwrap();
    fs::write(dir.path().join("source/.DS_Store"), "junk\n").unwrap();

    let output = xc()
        .current_dir(dir.path())
        .args(["backup", "source", "backups", "--label", "junk", "--json"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let descriptor: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(descriptor["creation_result"], "complete");
    let record = fs::read_dir(dir.path().join("backups"))
        .unwrap()
        .flatten()
        .map(|e| e.path().join("record.json"))
        .find(|p| p.is_file())
        .expect("backup record");

    let restore = dir.path().join("restore");
    xc().current_dir(dir.path())
        .args([
            "restore",
            record.to_str().unwrap(),
            restore.to_str().unwrap(),
        ])
        .assert()
        .success();
    let found = walk_for(&restore, ".DS_Store");
    assert!(found, ".DS_Store did not survive backup+restore");
}

fn walk_for(root: &Path, name: &str) -> bool {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.file_name().is_some_and(|n| n == name) {
                return true;
            }
            if path.is_dir() {
                stack.push(path);
            }
        }
    }
    false
}

/// Restoring keeps everything by default and the receipt names the
/// sidecars it kept.
#[test]
fn unpack_restores_and_names_sidecars() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    xc().current_dir(dir.path())
        .args(["pack", "tree", "--output", "out.tar.zst", "--include-junk"])
        .assert()
        .success();

    let asserted = xc()
        .current_dir(dir.path())
        .args(["unpack", "out.tar.zst", "--output", "restored"])
        .assert()
        .success();
    let stderr = String::from_utf8_lossy(&asserted.get_output().stderr).to_string();
    assert!(stderr.contains("OS-junk"), "{stderr}");
    assert!(stderr.contains("--no-junk drops them"), "{stderr}");
    assert!(
        dir.path()
            .join("restored/tree/__MACOSX/._keep.txt")
            .is_file(),
        "{stderr}"
    );
}

/// `--no-junk` drops the fixed list and reports the count as skipped.
#[test]
fn unpack_no_junk_skips_and_counts() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    xc().current_dir(dir.path())
        .args(["pack", "tree", "--output", "out.tar.zst", "--include-junk"])
        .assert()
        .success();

    let asserted = xc()
        .current_dir(dir.path())
        .args(["unpack", "out.tar.zst", "--output", "restored", "--no-junk"])
        .assert()
        .failure();
    // Skipped is a count, not an error — but it still exits 2, like every
    // other skipped restore.
    assert_eq!(asserted.get_output().status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&asserted.get_output().stderr).to_string();
    assert!(stderr.contains("skipped"), "{stderr}");
    assert_eq!(
        fs::read(dir.path().join("restored/tree/keep.txt")).unwrap(),
        b"keep\n"
    );
    assert!(!dir.path().join("restored/tree/.DS_Store").exists());
    assert!(!dir.path().join("restored/tree/__MACOSX").exists());
}

/// The long listing marks junk so the user can see it before deciding.
#[test]
fn list_long_marks_junk() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    xc().current_dir(dir.path())
        .args(["pack", "tree", "--output", "out.tar.zst", "--include-junk"])
        .assert()
        .success();

    let asserted = xc()
        .current_dir(dir.path())
        .args(["list", "out.tar.zst", "--format", "long"])
        .assert()
        .success();
    let stdout = String::from_utf8_lossy(&asserted.get_output().stdout).to_string();
    assert!(stdout.contains("tree/.DS_Store (junk)"), "{stdout}");
    assert!(
        stdout.contains("tree/__MACOSX/._keep.txt (junk)"),
        "{stdout}"
    );
    // The column count the TSV contract relies on is unchanged.
    for line in stdout.lines().filter(|l| !l.trim().is_empty()) {
        assert_eq!(line.matches('\t').count(), 8, "{line}");
    }
    assert!(!stdout.contains("tree/keep.txt (junk)"), "{stdout}");
}

/// The policy is visible in `--explain` and `--dry-run`, never silent.
#[test]
fn explain_and_dry_run_name_policy() {
    let dir = tempdir().unwrap();
    seed(dir.path());

    let asserted = xc()
        .current_dir(dir.path())
        .args([
            "pack",
            "tree",
            "--output",
            "out.tar.zst",
            "--explain",
            "--dry-run",
        ])
        .assert()
        .success();
    let stderr = String::from_utf8_lossy(&asserted.get_output().stderr).to_string();
    assert!(stderr.contains("junk:"), "{stderr}");
    assert!(stderr.contains("--include-junk"), "{stderr}");
}
