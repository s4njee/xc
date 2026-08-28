//! v1 stream matrix: tar, tar.zst, tar.gz, tar.xz, raw zst/gz/xz.

use assert_cmd::Command;
use predicates::str::contains;
use std::fs;
use std::path::Path;
use std::process::{Command as StdCommand, Stdio};
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

fn seed_folder(dir: &Path) {
    let folder = dir.join("folder");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("hello.txt"), b"hello matrix\n").unwrap();
    fs::create_dir(folder.join("sub")).unwrap();
    fs::write(folder.join("sub/nested.txt"), b"nested\n").unwrap();
}

fn round_trip(create_args: &[&str], archive: &str) {
    let dir = tempdir().unwrap();
    seed_folder(dir.path());
    let mut args: Vec<&str> = create_args.to_vec();
    args.push("folder");
    args.push(archive);
    xc().current_dir(dir.path()).args(&args).assert().success();

    xc().current_dir(dir.path())
        .args(["-l", archive])
        .assert()
        .success()
        .stdout(contains("hello.txt"));

    xc().current_dir(dir.path())
        .args(["-x", archive, "restore"])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("restore/folder/hello.txt")).unwrap(),
        b"hello matrix\n"
    );
    assert_eq!(
        fs::read(dir.path().join("restore/folder/sub/nested.txt")).unwrap(),
        b"nested\n"
    );
}

fn raw_round_trip(flag: &str, dest: &str, extracted: &str) {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("blob.bin"), b"raw payload").unwrap();
    xc().current_dir(dir.path())
        .args([flag, "-3", "blob.bin", dest])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["-x", dest, "out"])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("out").join(extracted)).unwrap(),
        b"raw payload"
    );
}

#[test]
fn tar_uncompressed() {
    round_trip(&["--tar"], "out.tar");
}

#[test]
fn tar_zst() {
    round_trip(&["--zstd", "-3", "-T1"], "out.tar.zst");
}

#[test]
fn tar_gz() {
    round_trip(&["--gzip", "-3"], "out.tar.gz");
}

#[test]
fn tar_xz() {
    round_trip(&["--xz", "-1", "-T1"], "out.tar.xz");
}

#[test]
fn infer_tar_gz_from_extension() {
    round_trip(&[], "out.tar.gz");
}

#[test]
fn infer_tar_xz_from_extension() {
    round_trip(&["-1"], "out.tar.xz");
}

#[test]
fn infer_tar_from_extension() {
    round_trip(&[], "out.tar");
}

#[test]
fn raw_zst() {
    raw_round_trip("--zstd", "blob.bin.zst", "blob.bin");
}

#[test]
fn raw_gz() {
    raw_round_trip("--gzip", "blob.bin.gz", "blob.bin");
}

#[test]
fn raw_xz() {
    raw_round_trip("--xz", "blob.bin.xz", "blob.bin");
}

#[test]
fn gzip_threads_note_under_verbose() {
    let dir = tempdir().unwrap();
    seed_folder(dir.path());
    xc().current_dir(dir.path())
        .args(["-v", "--gzip", "-T0", "folder", "out.tar.gz"])
        .assert()
        .success()
        .stderr(contains("gzip is single-threaded"));
}

#[test]
fn gzip_interop_system_tools() {
    let dir = tempdir().unwrap();
    seed_folder(dir.path());
    xc().current_dir(dir.path())
        .args(["--gzip", "-3", "folder", "out.tar.gz"])
        .assert()
        .success();
    let mut gzip = StdCommand::new("gzip")
        .args(["-dc", "out.tar.gz"])
        .current_dir(dir.path())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let tar = StdCommand::new("tar")
        .args(["tf", "-"])
        .stdin(gzip.stdout.take().unwrap())
        .output()
        .unwrap();
    gzip.wait().unwrap();
    assert!(
        tar.status.success(),
        "{}",
        String::from_utf8_lossy(&tar.stderr)
    );
    let listing = String::from_utf8_lossy(&tar.stdout);
    assert!(listing.contains("hello.txt"), "{listing}");
}

#[test]
fn xz_interop_system_tools() {
    let dir = tempdir().unwrap();
    seed_folder(dir.path());
    xc().current_dir(dir.path())
        .args(["--xz", "-1", "folder", "out.tar.xz"])
        .assert()
        .success();
    let mut xz = StdCommand::new("xz")
        .args(["-dc", "out.tar.xz"])
        .current_dir(dir.path())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let tar = StdCommand::new("tar")
        .args(["tf", "-"])
        .stdin(xz.stdout.take().unwrap())
        .output()
        .unwrap();
    xz.wait().unwrap();
    assert!(
        tar.status.success(),
        "{}",
        String::from_utf8_lossy(&tar.stderr)
    );
    let listing = String::from_utf8_lossy(&tar.stdout);
    assert!(listing.contains("hello.txt"), "{listing}");
}

#[test]
fn system_gzip_tar_opens_with_xc() {
    let dir = tempdir().unwrap();
    seed_folder(dir.path());
    let status = StdCommand::new("sh")
        .args(["-c", "tar cf - folder | gzip -c > sys.tar.gz"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    xc().current_dir(dir.path())
        .args(["-l", "sys.tar.gz"])
        .assert()
        .success()
        .stdout(contains("hello.txt"));
}

#[test]
fn tgz_extension() {
    round_trip(&[], "out.tgz");
}
