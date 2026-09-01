use assert_cmd::Command;
use predicates::str::contains;
use serde_json::Value;
use std::fs;
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

fn seed(dir: &std::path::Path) {
    fs::create_dir(dir.join("tree")).unwrap();
    fs::write(dir.join("tree/a.txt"), b"hello").unwrap();
}

#[test]
fn info_json_reports_validated_tar_totals() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    xc().current_dir(dir.path())
        .args(["tree", "out.tar"])
        .assert()
        .success();

    let output = xc()
        .current_dir(dir.path())
        .args(["info", "--json", "out.tar"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let report: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(report["schema_version"], "xc.info.v1");
    assert_eq!(report["format"], "tar");
    assert_eq!(report["members"], 2);
    assert_eq!(report["regular_files"], 1);
    assert_eq!(report["directories"], 1);
    assert_eq!(report["logical_size"], 5);
    assert!(report["warnings"].as_array().unwrap().is_empty());
}

#[test]
fn list_command_supports_long_and_json_output() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    xc().current_dir(dir.path())
        .args(["tree", "out.zip"])
        .assert()
        .success();

    xc().current_dir(dir.path())
        .args(["list", "--format", "long", "out.zip"])
        .assert()
        .success()
        .stdout(contains("tree/a.txt"));

    let output = xc()
        .current_dir(dir.path())
        .args(["list", "--format", "json", "out.zip"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let listing: Value = serde_json::from_slice(&output).unwrap();
    assert_eq!(listing["schema_version"], "xc.list.v1");
    assert_eq!(listing["members"].as_array().unwrap().len(), 2);
    assert_eq!(listing["members"][1]["type"], "file");
}

#[test]
fn info_accepts_explicit_format_for_stdin() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let archive = xc()
        .current_dir(dir.path())
        .args(["--format", "tar.zst", "tree", "-"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();

    xc().current_dir(dir.path())
        .args(["info", "--format", "tar.zst", "--json", "-"])
        .write_stdin(archive)
        .assert()
        .success()
        .stdout(contains("\"format\": \"tar.zst\""));
}
