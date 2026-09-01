use assert_cmd::Command;
use predicates::prelude::PredicateBooleanExt;
use predicates::str::contains;
use std::fs;
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

fn archive_fixture(dir: &std::path::Path, archive: &str) {
    fs::create_dir_all(dir.join("tree/sub")).unwrap();
    fs::write(dir.join("tree/keep.txt"), b"keep\n").unwrap();
    fs::write(dir.join("tree/skip.log"), b"skip\n").unwrap();
    fs::write(dir.join("tree/sub/nested.txt"), b"nested\n").unwrap();
    xc().current_dir(dir)
        .args(["tree", archive])
        .assert()
        .success();
}

#[test]
fn include_filters_list_and_extract_before_strip() {
    let dir = tempdir().unwrap();
    archive_fixture(dir.path(), "out.tar");

    let listed = xc()
        .current_dir(dir.path())
        .args(["-l", "--include", "*.txt", "out.tar"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let listed = String::from_utf8_lossy(&listed);
    assert!(listed.contains("tree/keep.txt"), "{listed}");
    assert!(listed.contains("tree/sub/nested.txt"), "{listed}");
    assert!(!listed.contains("skip.log"), "{listed}");

    xc().current_dir(dir.path())
        .args([
            "-x",
            "--include",
            "tree/keep.txt",
            "--strip-components",
            "1",
            "out.tar",
            "restore",
        ])
        .assert()
        .success();
    assert!(dir.path().join("restore/keep.txt").is_file());
    assert!(!dir.path().join("restore/sub/nested.txt").exists());
}

#[test]
fn exact_member_and_members_from_support_newline_and_nul() {
    let dir = tempdir().unwrap();
    archive_fixture(dir.path(), "out.tar");

    let listed = xc()
        .current_dir(dir.path())
        .args(["-l", "--member", "tree/keep.txt", "out.tar"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    assert_eq!(String::from_utf8_lossy(&listed), "tree/keep.txt\n");

    fs::write(
        dir.path().join("members"),
        b"tree/keep.txt\ntree/sub/nested.txt\n",
    )
    .unwrap();
    let listed = xc()
        .current_dir(dir.path())
        .args(["-l", "--members-from", "members", "out.tar"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let listed = String::from_utf8_lossy(&listed);
    assert!(listed.contains("tree/keep.txt"), "{listed}");
    assert!(listed.contains("tree/sub/nested.txt"), "{listed}");
    assert!(!listed.contains("skip.log"), "{listed}");

    fs::write(dir.path().join("members.null"), b"tree/skip.log\0").unwrap();
    xc().current_dir(dir.path())
        .args(["-l", "--null", "--members-from", "members.null", "out.tar"])
        .assert()
        .success()
        .stdout("tree/skip.log\n");
}

#[test]
fn exclude_wins_over_include_and_exact_missing_is_distinct() {
    let dir = tempdir().unwrap();
    archive_fixture(dir.path(), "out.tar");

    xc().current_dir(dir.path())
        .args([
            "-x",
            "--include",
            "*.txt",
            "--exclude",
            "tree/keep.txt",
            "out.tar",
            "restore",
        ])
        .assert()
        .success();
    assert!(!dir.path().join("restore/tree/keep.txt").exists());
    assert!(dir.path().join("restore/tree/sub/nested.txt").is_file());

    xc().current_dir(dir.path())
        .args(["-l", "--member", "tree/nope.txt", "out.tar"])
        .assert()
        .code(1)
        .stderr(contains("requested member 'tree/nope.txt' was not found"));

    xc().current_dir(dir.path())
        .args([
            "-l",
            "--member",
            "tree/keep.txt",
            "--exclude",
            "tree/keep.txt",
            "out.tar",
        ])
        .assert()
        .success()
        .stdout("")
        .stderr(contains("was excluded by --exclude"));
}

#[test]
fn selection_is_available_for_zip_and_test_mode() {
    let dir = tempdir().unwrap();
    archive_fixture(dir.path(), "out.zip");

    xc().current_dir(dir.path())
        .args(["-l", "--include", "*.txt", "out.zip"])
        .assert()
        .success()
        .stdout(contains("tree/keep.txt"))
        .stdout(contains("tree/sub/nested.txt"))
        .stdout(predicates::str::contains("skip.log").not());
    xc().current_dir(dir.path())
        .args(["-t", "--member", "tree/keep.txt", "out.zip"])
        .assert()
        .success();

    archive_fixture(dir.path(), "out.7z");
    xc().current_dir(dir.path())
        .args(["-l", "--include", "*.txt", "out.7z"])
        .assert()
        .success()
        .stdout(contains("tree/keep.txt"))
        .stdout(contains("tree/sub/nested.txt"))
        .stdout(predicates::str::contains("skip.log").not());
}
