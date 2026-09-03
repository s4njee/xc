//! U11: restore one thing, or read it, without the classic surface.
//!
//! `xc unpack ARCHIVE --only PATH...` takes exact names and include globs
//! alike; `xc cat ARCHIVE MEMBER` prints one member to stdout under the
//! A18 stream contract. The classic `--member` spelling keeps working.

use assert_cmd::Command;
use std::fs;
use std::path::Path;
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

fn seed(dir: &Path) {
    let photos = dir.join("photos");
    fs::create_dir(&photos).unwrap();
    fs::write(photos.join("config.yml"), "cfg: 1\n").unwrap();
    fs::write(photos.join("a.jpg"), "img\n").unwrap();
    let sub = photos.join("sub");
    fs::create_dir(&sub).unwrap();
    fs::write(sub.join("b.yml"), "deep\n").unwrap();
    // Five validated members: photos, config.yml, a.jpg, sub, sub/b.yml.
    xc().current_dir(dir)
        .args(["pack", "photos", "--output", "photos.tar.zst"])
        .assert()
        .success();
    // Move the source aside so derived destinations are free.
    fs::rename(dir.join("photos"), dir.join("photos-src")).unwrap();
}

/// An exact `--only` restores just that member, under the smart
/// destination, with a receipt that says what it took out of what.
#[test]
fn only_exact_restores_one_of_many() {
    let dir = tempdir().unwrap();
    seed(dir.path());

    let asserted = xc()
        .current_dir(dir.path())
        .args(["unpack", "photos.tar.zst", "--only", "photos/config.yml"])
        .assert()
        .success();
    let stderr = String::from_utf8_lossy(&asserted.get_output().stderr).to_string();
    assert!(stderr.contains("restored 1 of 5 entries"), "{stderr}");
    assert!(stderr.contains("to photos"), "{stderr}");
    assert_eq!(
        fs::read(dir.path().join("photos/config.yml")).unwrap(),
        b"cfg: 1\n"
    );
    assert!(!dir.path().join("photos/a.jpg").exists());
    assert!(!dir.path().join("photos/photos").exists());
}

/// A glob `--only` restores every match, with an explicit destination.
#[test]
fn only_glob_restores_matches() {
    let dir = tempdir().unwrap();
    seed(dir.path());

    xc().current_dir(dir.path())
        .args([
            "unpack",
            "photos.tar.zst",
            "--only",
            "photos/*.yml",
            "--output",
            "ymld",
        ])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("ymld/photos/config.yml")).unwrap(),
        b"cfg: 1\n"
    );
    assert_eq!(
        fs::read(dir.path().join("ymld/photos/sub/b.yml")).unwrap(),
        b"deep\n"
    );
    assert!(!dir.path().join("ymld/photos/a.jpg").exists());
}

/// A missing exact name is an error before any write, as A13 requires.
#[test]
fn only_missing_exact_fails_without_writing() {
    let dir = tempdir().unwrap();
    seed(dir.path());

    let asserted = xc()
        .current_dir(dir.path())
        .args(["unpack", "photos.tar.zst", "--only", "photos/nope.txt"])
        .assert()
        .failure();
    assert_eq!(asserted.get_output().status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&asserted.get_output().stderr).to_string();
    assert!(
        stderr.contains("requested member 'photos/nope.txt' was not found"),
        "{stderr}"
    );
    assert!(!dir.path().join("photos").exists());
}

/// `--only` on a non-tar archive restores through the same machinery.
#[test]
fn only_works_for_zip() {
    let dir = tempdir().unwrap();
    let photos = dir.path().join("photos");
    fs::create_dir(&photos).unwrap();
    fs::write(photos.join("config.yml"), "cfg: 1\n").unwrap();
    fs::write(photos.join("a.jpg"), "img\n").unwrap();
    xc().current_dir(dir.path())
        .args(["--zip", "photos", "z.zip", "-q"])
        .assert()
        .success();
    fs::rename(dir.path().join("photos"), dir.path().join("photos-src")).unwrap();

    xc().current_dir(dir.path())
        .args([
            "unpack",
            "z.zip",
            "--only",
            "photos/a.jpg",
            "--output",
            "out",
        ])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("out/photos/a.jpg")).unwrap(),
        b"img\n"
    );
    assert!(!dir.path().join("out/photos/config.yml").exists());
}

/// `xc cat` writes exactly the member's bytes to stdout and nothing else.
#[test]
fn cat_prints_bytes_to_stdout_only() {
    let dir = tempdir().unwrap();
    seed(dir.path());

    let asserted = xc()
        .current_dir(dir.path())
        .args(["cat", "photos.tar.zst", "photos/config.yml"])
        .assert()
        .success();
    let out = asserted.get_output();
    assert_eq!(out.stdout, b"cfg: 1\n");
    assert!(
        !String::from_utf8_lossy(&out.stderr).contains("cfg: 1"),
        "member bytes leaked to stderr"
    );
}

/// A directory member is a usage error that names `--only`.
#[test]
fn cat_directory_names_only() {
    let dir = tempdir().unwrap();
    seed(dir.path());

    let asserted = xc()
        .current_dir(dir.path())
        .args(["cat", "photos.tar.zst", "photos/sub"])
        .assert()
        .failure();
    assert_eq!(asserted.get_output().status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&asserted.get_output().stderr).to_string();
    assert!(stderr.contains("--only"), "{stderr}");
}

/// Two members are a usage error that names `--only`.
#[test]
fn cat_two_members_names_only() {
    let dir = tempdir().unwrap();
    seed(dir.path());

    let asserted = xc()
        .current_dir(dir.path())
        .args(["cat", "photos.tar.zst", "photos/a.jpg", "photos/config.yml"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&asserted.get_output().stderr).to_string();
    assert!(stderr.contains("--only"), "{stderr}");
}

/// A missing member is an error, not empty output.
#[test]
fn cat_missing_member_fails() {
    let dir = tempdir().unwrap();
    seed(dir.path());

    xc().current_dir(dir.path())
        .args(["cat", "photos.tar.zst", "nope.txt"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("was not found"));
}

/// The classic `--member` spelling keeps working.
#[test]
fn classic_member_still_works() {
    let dir = tempdir().unwrap();
    seed(dir.path());

    xc().current_dir(dir.path())
        .args([
            "-x",
            "--member",
            "photos/a.jpg",
            "photos.tar.zst",
            "restore",
        ])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("restore/photos/a.jpg")).unwrap(),
        b"img\n"
    );
}

/// Both spellings are in `xc help examples` …
#[test]
fn help_examples_names_both_spellings() {
    xc().args(["help", "examples"])
        .assert()
        .success()
        .stdout(predicates::str::contains("--only"))
        .stdout(predicates::str::contains("xc cat photos.tar.zst"))
        .stdout(predicates::str::contains("-x --member"));
}

/// … and `cat` is completable in all three shells.
#[test]
fn completions_cover_cat() {
    for file in [
        "docs/generated/xc.bash",
        "docs/generated/_xc",
        "docs/generated/xc.fish",
    ] {
        let text = fs::read_to_string(file).unwrap();
        assert!(text.contains("cat"), "{file} has no cat completion");
    }
}
