#![cfg(unix)]

use assert_cmd::Command;
use predicates::str::contains;
use std::fs;
use std::path::Path;
use std::process::Command as StdCommand;
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

fn test_xattr_name() -> &'static str {
    if cfg!(target_os = "linux") {
        "user.xc.test"
    } else {
        "xc.test"
    }
}

fn set_test_xattr(path: &Path, value: &[u8]) {
    xattr::set(path, test_xattr_name(), value).unwrap();
}

fn get_test_xattr(path: &Path) -> Option<Vec<u8>> {
    xattr::get(path, test_xattr_name()).unwrap()
}

fn gtar() -> Option<&'static str> {
    for candidate in ["gtar", "tar"] {
        let ok = StdCommand::new(candidate)
            .arg("--version")
            .output()
            .ok()
            .is_some_and(|out| String::from_utf8_lossy(&out.stdout).contains("GNU tar"));
        if ok {
            return Some(candidate);
        }
    }
    None
}

fn skip_if_gnu_xattrs_unavailable(stderr: &[u8]) -> bool {
    // Homebrew's macOS gtar often accepts `--xattrs` but is built without it.
    String::from_utf8_lossy(stderr).contains("XATTR support is not available")
}

fn bsdtar() -> Option<&'static str> {
    for candidate in ["bsdtar", "tar"] {
        let ok = StdCommand::new(candidate)
            .arg("--version")
            .output()
            .ok()
            .is_some_and(|out| String::from_utf8_lossy(&out.stdout).contains("bsdtar"));
        if ok {
            return Some(candidate);
        }
    }
    None
}

#[test]
fn tar_round_trips_extended_attributes() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("source");
    fs::create_dir(&source).unwrap();
    let file = source.join("notes.txt");
    fs::write(&file, b"hello").unwrap();
    set_test_xattr(&file, b"keep-me");

    xc().current_dir(dir.path())
        .args(["--xattrs", "source", "archive.tar.zst"])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["-x", "archive.tar.zst", "restore"])
        .assert()
        .success();

    let restored = dir.path().join("restore/source/notes.txt");
    assert_eq!(
        get_test_xattr(&restored).as_deref(),
        Some(b"keep-me".as_slice())
    );
}

#[test]
fn no_preserve_xattrs_skips_restoration() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("source");
    fs::create_dir(&source).unwrap();
    let file = source.join("notes.txt");
    fs::write(&file, b"hello").unwrap();
    set_test_xattr(&file, b"keep-me");

    xc().current_dir(dir.path())
        .args(["--xattrs", "source", "archive.tar.zst"])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args([
            "-x",
            "--no-preserve",
            "xattrs",
            "archive.tar.zst",
            "restore",
        ])
        .assert()
        .success();

    let restored = dir.path().join("restore/source/notes.txt");
    assert_eq!(get_test_xattr(&restored), None);
}

#[test]
fn zip_drops_xattrs_with_exit_2() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("source");
    fs::create_dir(&source).unwrap();
    let file = source.join("notes.txt");
    fs::write(&file, b"hello").unwrap();
    set_test_xattr(&file, b"keep-me");

    xc().current_dir(dir.path())
        .args(["--xattrs", "--zip", "source", "archive.zip"])
        .assert()
        .code(2)
        .stderr(contains("ZIP does not store extended attributes"));
}

#[test]
fn zip_strict_metadata_fails_closed() {
    // `--xattrs` is what asks for them to be stored; `--strict-metadata` then
    // refuses a format that cannot hold them. Without `--xattrs` there is
    // nothing to drop, so nothing to fail about.
    let dir = tempdir().unwrap();
    let source = dir.path().join("source");
    fs::create_dir(&source).unwrap();
    let file = source.join("notes.txt");
    fs::write(&file, b"hello").unwrap();
    set_test_xattr(&file, b"keep-me");

    xc().current_dir(dir.path())
        .args([
            "--xattrs",
            "--zip",
            "--strict-metadata",
            "source",
            "archive.zip",
        ])
        .assert()
        .code(1)
        .stderr(contains("strict-metadata"));
}

#[test]
fn gnu_tar_reads_xc_xattrs() {
    let Some(tar) = gtar() else {
        return;
    };
    let dir = tempdir().unwrap();
    let source = dir.path().join("source");
    fs::create_dir(&source).unwrap();
    let file = source.join("notes.txt");
    fs::write(&file, b"hello").unwrap();
    set_test_xattr(&file, b"from-xc");

    // S23 made extended attributes opt-in for `pack`, so this has to ask for
    // them. It went unnoticed because the test skips where GNU tar is absent,
    // which is every macOS run.
    xc().current_dir(dir.path())
        .args(["--xattrs", "source", "archive.tar"])
        .assert()
        .success();

    let restore = dir.path().join("gnu");
    fs::create_dir(&restore).unwrap();
    let output = StdCommand::new(tar)
        .current_dir(&restore)
        .args([
            "--xattrs",
            "--xattrs-include=*",
            "-xf",
            dir.path().join("archive.tar").to_str().unwrap(),
        ])
        .output()
        .unwrap();
    if skip_if_gnu_xattrs_unavailable(&output.stderr) {
        return;
    }
    assert!(output.status.success(), "GNU tar extract failed");
    assert_eq!(
        get_test_xattr(&restore.join("source/notes.txt")).as_deref(),
        Some(b"from-xc".as_slice())
    );
}

#[test]
fn xc_reads_gnu_tar_xattrs() {
    let Some(tar) = gtar() else {
        return;
    };
    let dir = tempdir().unwrap();
    let source = dir.path().join("source");
    fs::create_dir(&source).unwrap();
    let file = source.join("notes.txt");
    fs::write(&file, b"hello").unwrap();
    set_test_xattr(&file, b"from-gnu");

    let archive = dir.path().join("gnu.tar");
    let output = StdCommand::new(tar)
        .current_dir(dir.path())
        .args([
            "--format=pax",
            "--xattrs",
            "--xattrs-include=*",
            "-cf",
            archive.to_str().unwrap(),
            "source",
        ])
        .output()
        .unwrap();
    if skip_if_gnu_xattrs_unavailable(&output.stderr) {
        return;
    }
    assert!(output.status.success(), "GNU tar create failed");

    xc().current_dir(dir.path())
        .args(["-x", "gnu.tar", "restore"])
        .assert()
        .success();
    assert_eq!(
        get_test_xattr(&dir.path().join("restore/source/notes.txt")).as_deref(),
        Some(b"from-gnu".as_slice())
    );
}

#[test]
fn xc_reads_bsdtar_xattrs() {
    let Some(tar) = bsdtar() else {
        return;
    };
    let dir = tempdir().unwrap();
    let source = dir.path().join("source");
    fs::create_dir(&source).unwrap();
    let file = source.join("notes.txt");
    fs::write(&file, b"hello").unwrap();
    set_test_xattr(&file, b"from-bsd");

    let archive = dir.path().join("bsd.tar");
    let status = StdCommand::new(tar)
        .current_dir(dir.path())
        .args([
            "--format",
            "pax",
            "-cf",
            archive.to_str().unwrap(),
            "source",
        ])
        .status()
        .unwrap();
    assert!(status.success(), "bsdtar create failed");

    xc().current_dir(dir.path())
        .args(["-x", "bsd.tar", "restore"])
        .assert()
        .success();
    assert_eq!(
        get_test_xattr(&dir.path().join("restore/source/notes.txt")).as_deref(),
        Some(b"from-bsd".as_slice())
    );
}

#[cfg(target_os = "macos")]
#[test]
fn tar_round_trips_resource_fork() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("source");
    fs::create_dir(&source).unwrap();
    let file = source.join("forked.txt");
    fs::write(&file, b"body").unwrap();
    xattr::set(&file, "com.apple.ResourceFork", b"FORKDATA").unwrap();

    xc().current_dir(dir.path())
        .args(["--xattrs", "source", "archive.tar.zst"])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["-x", "archive.tar.zst", "restore"])
        .assert()
        .success();

    let restored = dir.path().join("restore/source/forked.txt");
    assert_eq!(
        xattr::get(&restored, "com.apple.ResourceFork")
            .unwrap()
            .as_deref(),
        Some(b"FORKDATA".as_slice())
    );
}

#[cfg(target_os = "linux")]
#[test]
fn tar_round_trips_posix_acl() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("source");
    fs::create_dir(&source).unwrap();
    let file = source.join("acl.txt");
    fs::write(&file, b"acl").unwrap();
    let setfacl = StdCommand::new("setfacl")
        .args(["-m", "u:0:rwx", file.to_str().unwrap()])
        .status();
    let Ok(status) = setfacl else {
        return;
    };
    if !status.success() {
        return;
    }

    xc().current_dir(dir.path())
        .args(["--xattrs", "source", "archive.tar.zst"])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["-x", "archive.tar.zst", "restore"])
        .assert()
        .success();

    let restored = dir.path().join("restore/source/acl.txt");
    let getfacl = StdCommand::new("getfacl")
        .arg(restored)
        .output()
        .expect("getfacl");
    let text = String::from_utf8_lossy(&getfacl.stdout);
    assert!(
        text.contains("user:root:rwx") || text.contains("user:0:rwx"),
        "{text}"
    );
}
