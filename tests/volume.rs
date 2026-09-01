use assert_cmd::Command;
use predicates::str::contains;
use std::fs;
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

#[test]
fn volume_creation_discovers_parts_from_any_part() {
    let dir = tempdir().unwrap();
    fs::create_dir_all(dir.path().join("folder")).unwrap();
    fs::write(dir.path().join("folder/payload.txt"), vec![b'x'; 32 * 1024]).unwrap();

    xc().current_dir(dir.path())
        .args(["--volume-size", "100B", "folder", "archive.tar.zst"])
        .assert()
        .success();
    assert!(!dir.path().join("archive.tar.zst").exists());
    assert!(dir.path().join("archive.tar.zst.001").exists());
    assert!(dir.path().join("archive.tar.zst.002").exists());

    xc().current_dir(dir.path())
        .args(["-l", "archive.tar.zst.002"])
        .assert()
        .success()
        .stdout(contains("folder/payload.txt"));
    xc().current_dir(dir.path())
        .args(["-t", "archive.tar.zst.001"])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["-x", "archive.tar.zst.002", "restore"])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("restore/folder/payload.txt")).unwrap(),
        vec![b'x'; 32 * 1024]
    );
}

#[test]
fn missing_volume_is_rejected_before_archive_processing() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("archive.tar.zst.001"), b"not an archive").unwrap();
    fs::write(dir.path().join("archive.tar.zst.003"), b"not an archive").unwrap();
    xc().current_dir(dir.path())
        .args(["-t", "archive.tar.zst.001"])
        .assert()
        .code(4)
        .stderr(contains("missing volume part"));
}

#[test]
fn volume_parts_are_not_overwritten() {
    let dir = tempdir().unwrap();
    fs::create_dir_all(dir.path().join("folder")).unwrap();
    fs::write(dir.path().join("folder/file"), b"payload").unwrap();
    fs::write(dir.path().join("archive.tar.zst.001"), b"keep").unwrap();
    xc().current_dir(dir.path())
        .args(["--volume-size", "1K", "folder", "archive.tar.zst"])
        .assert()
        .code(1)
        .stderr(contains("volume part"));
    assert_eq!(
        fs::read(dir.path().join("archive.tar.zst.001")).unwrap(),
        b"keep"
    );
}
