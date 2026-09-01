use assert_cmd::Command;
use predicates::str::contains;
use std::fs;
use std::path::Path;
use std::process::Command as StdCommand;
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

fn tool_exists(program: &str, arg: &str) -> bool {
    StdCommand::new(program)
        .arg(arg)
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

fn seed(dir: &Path) {
    fs::create_dir_all(dir.join("folder/sub")).unwrap();
    fs::write(dir.join("folder/hello.txt"), b"hello lz4\n").unwrap();
    fs::write(dir.join("folder/sub/nested.txt"), b"nested\n").unwrap();
}

#[test]
fn system_tar_lz4_is_listed_tested_and_extracted() {
    if !tool_exists("lz4", "--version") || !tool_exists("tar", "--version") {
        eprintln!("skipping: no system lz4/tar");
        return;
    }
    let dir = tempdir().unwrap();
    seed(dir.path());
    let tar_status = StdCommand::new("tar")
        .args(["-cf", "system.tar", "folder"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(tar_status.success());
    let lz4_status = StdCommand::new("lz4")
        .args(["-f", "system.tar", "system.tar.lz4"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(lz4_status.success());

    xc().current_dir(dir.path())
        .args(["-l", "system.tar.lz4"])
        .assert()
        .success()
        .stdout(contains("folder/hello.txt"));
    xc().current_dir(dir.path())
        .args(["-t", "system.tar.lz4"])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["-x", "system.tar.lz4", "restore"])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("restore/folder/hello.txt")).unwrap(),
        b"hello lz4\n"
    );
}

#[test]
fn lz4_creation_is_explicitly_read_only() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    xc().current_dir(dir.path())
        .args(["--format", "tar.lz4", "folder", "out.tar.lz4"])
        .assert()
        .code(1)
        .stderr(contains("read-only"));
    assert!(!dir.path().join("out.tar.lz4").exists());
}
