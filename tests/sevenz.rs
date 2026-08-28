use assert_cmd::Command;
use predicates::str::contains;
use std::fs;
use std::path::Path;
use std::process::Command as StdCommand;
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

fn sevenzz() -> Option<&'static str> {
    ["7zz", "7z"].into_iter().find(|bin| {
        StdCommand::new(bin)
            .arg("i")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    })
}

fn seed_folder(dir: &Path) {
    let folder = dir.join("folder");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("hello.txt"), b"hello 7z\n").unwrap();
    fs::create_dir(folder.join("sub")).unwrap();
    fs::write(folder.join("sub/nested.txt"), b"nested\n").unwrap();
}

#[test]
fn round_trip_7z() {
    let dir = tempdir().unwrap();
    seed_folder(dir.path());
    xc().current_dir(dir.path())
        .args(["--7z", "-3", "-T1", "folder", "out.7z"])
        .assert()
        .success();

    xc().current_dir(dir.path())
        .args(["-l", "out.7z"])
        .assert()
        .success()
        .stdout(contains("hello.txt"));

    xc().current_dir(dir.path())
        .args(["-t", "out.7z"])
        .assert()
        .success();

    xc().current_dir(dir.path())
        .args(["-x", "out.7z", "restore"])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("restore/folder/hello.txt")).unwrap(),
        b"hello 7z\n"
    );
    assert_eq!(
        fs::read(dir.path().join("restore/folder/sub/nested.txt")).unwrap(),
        b"nested\n"
    );
}

#[test]
fn infer_7z_from_extension() {
    let dir = tempdir().unwrap();
    seed_folder(dir.path());
    xc().current_dir(dir.path())
        .args(["folder", "out.7z"])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["-l", "out.7z"])
        .assert()
        .success()
        .stdout(contains("nested.txt"));
}

#[test]
fn xc_archive_opens_with_7zz() {
    let Some(bin) = sevenzz() else {
        eprintln!("skipping: no 7zz/7z on PATH");
        return;
    };
    let dir = tempdir().unwrap();
    seed_folder(dir.path());
    xc().current_dir(dir.path())
        .args(["--7z", "-1", "-T1", "folder", "out.7z"])
        .assert()
        .success();

    let listed = StdCommand::new(bin)
        .args(["l", "-bd", "out.7z"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(
        listed.status.success(),
        "{}",
        String::from_utf8_lossy(&listed.stderr)
    );
    let listing = String::from_utf8_lossy(&listed.stdout);
    assert!(listing.contains("hello.txt"), "{listing}");

    let extracted = StdCommand::new(bin)
        .args(["x", "-y", "-bd", "-orestore_sys", "out.7z"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(extracted.success());
    assert_eq!(
        fs::read(dir.path().join("restore_sys/folder/hello.txt")).unwrap(),
        b"hello 7z\n"
    );
}

#[test]
fn system_7zz_archive_opens_with_xc() {
    let Some(bin) = sevenzz() else {
        eprintln!("skipping: no 7zz/7z on PATH");
        return;
    };
    let dir = tempdir().unwrap();
    seed_folder(dir.path());
    let status = StdCommand::new(bin)
        .args(["a", "-bd", "-mx=1", "sys.7z", "folder"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    xc().current_dir(dir.path())
        .args(["-l", "sys.7z"])
        .assert()
        .success()
        .stdout(contains("hello.txt"));

    xc().current_dir(dir.path())
        .args(["-x", "sys.7z", "fromsys"])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("fromsys/folder/hello.txt")).unwrap(),
        b"hello 7z\n"
    );
}
