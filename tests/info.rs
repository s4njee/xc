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

/// `info`'s human output is a column of labels and values. Six of its twelve
/// rows used to sit a column right of the other six, because every line
/// carried its own padded literal. Assert the alignment itself rather than the
/// exact spacing of any one line, so a new row cannot quietly drift.
#[test]
fn info_human_output_is_aligned_and_readable() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("tree")).unwrap();
    // Big enough that the size renders in KiB rather than bytes, so the
    // human-readable path is the one under test.
    fs::write(dir.path().join("tree/big.bin"), vec![7u8; 40 * 1024]).unwrap();
    fs::write(dir.path().join("tree/a.txt"), b"hello").unwrap();
    xc().current_dir(dir.path())
        .args(["tree", "out.tar"])
        .assert()
        .success();

    let output = xc()
        .current_dir(dir.path())
        .args(["info", "out.tar"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let text = String::from_utf8(output).unwrap();

    let mut columns = std::collections::BTreeSet::new();
    for line in text.lines() {
        // Split on the first colon only: values contain colons of their own,
        // notably timestamps.
        let (label, rest) = line
            .split_once(':')
            .unwrap_or_else(|| panic!("info line is not `label: value`: {line:?}"));
        let padding = rest.len() - rest.trim_start().len();
        assert!(padding > 0, "no space after the label: {line:?}");
        columns.insert(label.len() + 1 + padding);
    }
    assert_eq!(
        columns.len(),
        1,
        "info values start in {} different columns: {columns:?}\n{text}",
        columns.len()
    );

    // Sizes read as sizes, and keep the exact count that `info` exists to
    // report.
    assert!(
        text.contains("logical size:    40.0 KiB (40965 bytes)"),
        "logical size should be human-readable with exact bytes:\n{text}"
    );

    // Timestamps are dates, not epoch seconds: `YYYY-MM-DDTHH:MM:SSZ`.
    let mtime = text
        .lines()
        .find(|line| line.starts_with("mtime range:"))
        .expect("info reports an mtime")
        .split_once(':')
        .unwrap()
        .1
        .trim()
        .to_string();
    let stamp = mtime.split("..").next().unwrap();
    assert_eq!(stamp.len(), 20, "unexpected timestamp shape: {stamp:?}");
    assert!(
        stamp.ends_with('Z') && stamp.as_bytes()[4] == b'-' && stamp.as_bytes()[10] == b'T',
        "timestamp is not ISO 8601 UTC: {stamp:?}"
    );
    assert!(
        !text.contains("mtime range:     1"),
        "epoch seconds leaked into the human output:\n{text}"
    );

    // --json keeps the exact values; the human view is a rendering, not the
    // source of truth.
    let json = xc()
        .current_dir(dir.path())
        .args(["info", "--json", "out.tar"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let report: Value = serde_json::from_slice(&json).unwrap();
    assert_eq!(report["logical_size"], 40965);
    assert!(report["oldest_mtime"].is_i64());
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
