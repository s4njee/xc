use assert_cmd::Command;
use predicates::str::contains;
use std::fs;
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

#[test]
fn files_from_accepts_nul_delimited_names_and_a_destination_only() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("a file.txt"), b"a").unwrap();
    fs::write(dir.path().join("-leading.txt"), b"b").unwrap();
    fs::write(
        dir.path().join("sources.list"),
        b"a file.txt\0-leading.txt\0",
    )
    .unwrap();

    xc().current_dir(dir.path())
        .args([
            "--null",
            "--verbatim-files-from",
            "--files-from",
            "sources.list",
            "out.tar",
        ])
        .assert()
        .success();

    xc().current_dir(dir.path())
        .args(["-x", "out.tar", "restore"])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("restore/a file.txt")).unwrap(),
        b"a"
    );
    assert_eq!(
        fs::read(dir.path().join("restore/-leading.txt")).unwrap(),
        b"b"
    );
}

#[test]
fn files_from_can_read_source_records_from_stdin() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("input.txt"), b"stdin list").unwrap();

    xc().current_dir(dir.path())
        .args(["--files-from", "-", "out.tar"])
        .write_stdin("input.txt\n")
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["-l", "out.tar"])
        .assert()
        .success()
        .stdout(contains("input.txt"));
}

#[test]
fn files_from_is_resolved_after_global_chdir_for_sources() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("work")).unwrap();
    fs::write(dir.path().join("work/input.txt"), b"chdir").unwrap();
    fs::write(dir.path().join("sources.list"), b"input.txt\n").unwrap();

    xc().current_dir(dir.path())
        .args(["-C", "work", "--files-from", "sources.list", "out.tar"])
        .assert()
        .success();
    assert!(dir.path().join("work/out.tar").is_file());
}

#[test]
fn duplicate_source_records_are_rejected_before_writing() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("input.txt"), b"duplicate").unwrap();
    fs::write(dir.path().join("sources.list"), b"input.txt\ninput.txt\n").unwrap();

    xc().current_dir(dir.path())
        .args(["--files-from", "sources.list", "out.tar"])
        .assert()
        .code(1)
        .stderr(contains("duplicate archive member name"));
    assert!(!dir.path().join("out.tar").exists());
}
