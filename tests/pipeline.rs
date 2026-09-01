use assert_cmd::Command;
use predicates::str::contains;
use std::fs;
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

fn seed(dir: &std::path::Path) {
    fs::create_dir_all(dir.join("tree/sub")).unwrap();
    fs::write(dir.join("tree/hello.txt"), b"hello pipeline\n").unwrap();
    fs::write(dir.join("tree/sub/nested.txt"), b"nested\n").unwrap();
}

#[test]
fn tar_stdout_can_be_extracted_listed_and_tested_from_stdin() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let created = xc()
        .current_dir(dir.path())
        .args(["--format", "tar.zst", "tree", "-"])
        .output()
        .unwrap();
    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );
    assert!(created.stdout.starts_with(b"\x28\xb5\x2f\xfd"));
    assert!(!created.stdout.windows(2).any(|window| window == b"xc"));

    xc().current_dir(dir.path())
        .args(["-x", "--format", "tar.zst", "-", "restore"])
        .write_stdin(created.stdout.clone())
        .assert()
        .success()
        .stderr(contains(""));
    assert_eq!(
        fs::read(dir.path().join("restore/tree/hello.txt")).unwrap(),
        b"hello pipeline\n"
    );

    xc().current_dir(dir.path())
        .args(["-l", "--format", "tar.zst", "-"])
        .write_stdin(created.stdout.clone())
        .assert()
        .success()
        .stdout(contains("tree/hello.txt"));
    xc().current_dir(dir.path())
        .args(["-t", "--format", "tar.zst", "-"])
        .write_stdin(created.stdout)
        .assert()
        .success();
}

#[test]
fn raw_stdout_round_trips_to_an_explicit_file() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("blob.bin"), b"raw pipeline payload").unwrap();
    let created = xc()
        .current_dir(dir.path())
        .args(["--format", "zstd", "blob.bin", "-"])
        .output()
        .unwrap();
    assert!(
        created.status.success(),
        "{}",
        String::from_utf8_lossy(&created.stderr)
    );

    xc().current_dir(dir.path())
        .args(["-x", "--format", "zstd", "-", "restored.bin"])
        .write_stdin(created.stdout)
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("restored.bin")).unwrap(),
        b"raw pipeline payload"
    );
}

#[test]
fn seekable_zip_stdin_is_spooled_and_zip_stdout_is_rejected() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    xc().current_dir(dir.path())
        .args(["--format", "zip", "tree", "archive.zip"])
        .assert()
        .success();
    let bytes = fs::read(dir.path().join("archive.zip")).unwrap();

    xc().current_dir(dir.path())
        .args(["-l", "--format", "zip", "-"])
        .write_stdin(bytes)
        .assert()
        .success()
        .stdout(contains("tree/hello.txt"));

    xc().current_dir(dir.path())
        .args(["--format", "zip", "tree", "-"])
        .assert()
        .code(1)
        .stderr(contains("seekable output file"));
}
