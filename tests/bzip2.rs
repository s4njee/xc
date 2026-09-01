use assert_cmd::Command;
use predicates::str::contains;
use std::fs;
use std::process::{Command as StdCommand, Stdio};
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

fn tool_exists(name: &str) -> bool {
    StdCommand::new(name)
        .arg("--help")
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

fn seed(dir: &std::path::Path) {
    fs::create_dir(dir.join("tree")).unwrap();
    fs::write(dir.join("tree/hello.txt"), b"hello bzip2\n").unwrap();
}

#[test]
fn tar_bzip2_round_trips_and_opens_with_system_tools() {
    if !tool_exists("bzip2") || !tool_exists("tar") {
        eprintln!("skipping: bzip2 or tar is not on PATH");
        return;
    }
    let dir = tempdir().unwrap();
    seed(dir.path());
    xc().current_dir(dir.path())
        .args(["--bzip2", "tree", "out.tar.bz2"])
        .assert()
        .success();
    let bytes = fs::read(dir.path().join("out.tar.bz2")).unwrap();
    assert_eq!(&bytes[..3], b"BZh");

    let mut decoder = StdCommand::new("bzip2")
        .args(["-d", "-c"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(decoder.stdin.as_mut().unwrap(), &bytes).unwrap();
    drop(decoder.stdin.take());
    let decoded = decoder.wait_with_output().unwrap();
    assert!(decoded.status.success());
    let mut tar = StdCommand::new("tar")
        .args(["tf", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    std::io::Write::write_all(tar.stdin.as_mut().unwrap(), &decoded.stdout).unwrap();
    drop(tar.stdin.take());
    let listing = tar.wait_with_output().unwrap();
    assert!(listing.status.success());
    assert!(String::from_utf8_lossy(&listing.stdout).contains("tree/hello.txt"));

    xc().current_dir(dir.path())
        .args(["-x", "out.tar.bz2", "restore"])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("restore/tree/hello.txt")).unwrap(),
        b"hello bzip2\n"
    );
}

#[test]
fn raw_bzip2_round_trips_and_accepts_concatenated_members() {
    if !tool_exists("bzip2") {
        eprintln!("skipping: bzip2 is not on PATH");
        return;
    }
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("input.bin"), b"raw bzip2 bytes").unwrap();
    xc().current_dir(dir.path())
        .args(["--bzip2", "input.bin", "out.bz2"])
        .assert()
        .success();
    let decoded = StdCommand::new("bzip2")
        .args(["-d", "-c", "out.bz2"])
        .current_dir(dir.path())
        .output()
        .unwrap();
    assert!(decoded.status.success());
    assert_eq!(decoded.stdout, b"raw bzip2 bytes");

    let first = StdCommand::new("bzip2")
        .args(["-c"])
        .current_dir(dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let second = StdCommand::new("bzip2")
        .args(["-c"])
        .current_dir(dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut first = first;
    std::io::Write::write_all(first.stdin.as_mut().unwrap(), b"one").unwrap();
    drop(first.stdin.take());
    let mut second = second;
    std::io::Write::write_all(second.stdin.as_mut().unwrap(), b"two").unwrap();
    drop(second.stdin.take());
    let first = first.wait_with_output().unwrap();
    let second = second.wait_with_output().unwrap();
    assert!(first.status.success() && second.status.success());
    let mut concatenated = first.stdout;
    concatenated.extend(second.stdout);
    fs::write(dir.path().join("concat.bz2"), concatenated).unwrap();

    xc().current_dir(dir.path())
        .args(["-x", "concat.bz2", "restore"])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("restore/concat")).unwrap(),
        b"onetwo"
    );

    let mut with_trailing = fs::read(dir.path().join("concat.bz2")).unwrap();
    with_trailing.extend_from_slice(b"not bzip2 data");
    fs::write(dir.path().join("trailing.bz2"), with_trailing).unwrap();
    xc().current_dir(dir.path())
        .args(["-t", "trailing.bz2"])
        .assert()
        .code(4)
        .stderr(contains("bz2 header missing"));
}

#[test]
fn bzip2_levels_are_clamped_to_the_format_range() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("input"), b"data").unwrap();
    xc().current_dir(dir.path())
        .args(["--bzip2", "--level", "0", "input", "out.bz2"])
        .assert()
        .success()
        .stderr(contains("clamped to 1"));
    xc().current_dir(dir.path())
        .args(["--bzip2", "--level", "12", "input", "out2.bz2"])
        .assert()
        .success()
        .stderr(contains("clamped to 9"));
}
