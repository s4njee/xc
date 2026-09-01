use assert_cmd::Command;
use predicates::str::contains;
use std::fs;
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

#[test]
fn reference_command_prints_plan() {
    let mut cmd = Command::cargo_bin("xc").unwrap();
    cmd.args([
        "--zstd",
        "-19",
        "-T0",
        "folder",
        "file.tar.zst",
        "--dry-run",
    ]);
    cmd.assert()
        .success()
        .stdout("")
        .stderr(contains("dry-run: no writes"))
        .stderr(contains("mode:      create"))
        .stderr(contains("container: tar"))
        .stderr(contains("codec:     zstd"))
        .stderr(contains("level:     19"))
        .stderr(contains("requested 0, all cores"))
        .stderr(contains("sources:   folder"))
        .stderr(contains("dest:      file.tar.zst"))
        .stderr(contains("--level 19"))
        .stderr(contains("--threads 0"));
}

#[test]
fn infer_codec_from_dest() {
    let mut cmd = Command::cargo_bin("xc").unwrap();
    cmd.args(["folder", "out.tar.zst", "--dry-run"]);
    cmd.assert()
        .success()
        .stderr(contains("codec:     zstd"))
        .stderr(contains("container: tar"))
        .stderr(contains("level:     3"));
}

#[test]
fn create_without_dest_is_usage_error() {
    let mut cmd = Command::cargo_bin("xc").unwrap();
    cmd.args(["folder"]);
    cmd.assert()
        .code(1)
        .stderr(contains("did you mean `xc pack folder`"));
}

#[test]
fn one_arg_archive_requires_an_explicit_intent() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("input.txt"), b"archive").unwrap();
    xc().current_dir(dir.path())
        .args(["input.txt", "backup.tar.zst"])
        .assert()
        .success();
    let mut cmd = xc();
    cmd.current_dir(dir.path())
        .args(["backup.tar.zst", "--dry-run"]);
    cmd.assert()
        .code(1)
        .stderr(contains("ambiguous one-path invocation"))
        .stderr(contains("xc unpack backup.tar.zst"));
}

#[test]
fn extract_plan_reports_the_selected_conflict_policy() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("input.txt"), b"archive").unwrap();
    xc().current_dir(dir.path())
        .args(["input.txt", "archive.tar"])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args([
            "-x",
            "--overwrite-if-newer",
            "archive.tar",
            "out",
            "--dry-run",
        ])
        .assert()
        .success()
        .stderr(predicates::str::contains("conflicts: overwrite-if-newer"));
}

#[test]
fn buf_size_flag_wins_over_environment_fallback() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("in"), b"data").unwrap();
    let output = xc()
        .current_dir(dir.path())
        .env("XC_BUF_SIZE", "64k")
        .args(["--dry-run", "--buf-size", "256k", "in", "out.zst"])
        .assert()
        .success()
        .get_output()
        .stderr
        .clone();
    let stderr = String::from_utf8(output).unwrap();
    assert!(
        stderr.contains("buf_size:  256.0 KiB (262144 bytes)"),
        "{stderr}"
    );
}

#[test]
fn buf_size_uses_environment_when_flag_is_absent() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("in"), b"data").unwrap();
    let output = xc()
        .current_dir(dir.path())
        .env("XC_BUF_SIZE", "64k")
        .args(["--dry-run", "in", "out.zst"])
        .assert()
        .success()
        .get_output()
        .stderr
        .clone();
    let stderr = String::from_utf8(output).unwrap();
    assert!(
        stderr.contains("buf_size:  64.0 KiB (65536 bytes)"),
        "{stderr}"
    );
}

#[test]
fn buf_size_below_minimum_is_rejected() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("in"), b"data").unwrap();
    xc().current_dir(dir.path())
        .args(["--dry-run", "--buf-size", "1k", "in", "out.zst"])
        .assert()
        .code(1)
        .stderr(predicates::str::contains("minimum is 4096"));
}

#[test]
fn digit_cluster_is_usage_error() {
    let mut cmd = Command::cargo_bin("xc").unwrap();
    cmd.args(["-cf9", "src", "dst.tar.zst"]);
    cmd.assert()
        .code(1)
        .stderr(contains("clustered flags with numbers"));
}

#[test]
fn mismatch_warns_and_honors_flag() {
    let mut cmd = Command::cargo_bin("xc").unwrap();
    cmd.args(["--gzip", "folder", "out.tar.zst", "--dry-run"]);
    cmd.assert()
        .success()
        .stderr(contains("codec:     gzip"))
        .stderr(contains("suggests tar.zst"));
}

#[test]
fn create_dry_run_reports_walk_results_without_creating_destination() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("tree")).unwrap();
    fs::write(dir.path().join("tree/keep.txt"), b"keep").unwrap();
    fs::write(dir.path().join("tree/skip.tmp"), b"skip").unwrap();

    xc().current_dir(dir.path())
        .args(["--dry-run", "--exclude", "*.tmp", "tree", "out.tar"])
        .assert()
        .success()
        .stderr(contains(
            "dry-run sources: included 2, excluded 1, skipped 0",
        ))
        .stderr(contains("include: tree/keep.txt"))
        .stderr(contains("dest:      out.tar"));
    assert!(!dir.path().join("out.tar").exists());
}

#[test]
fn extract_dry_run_rejects_a_corrupt_archive_before_writes() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("broken.tar"), [1u8; 1024]).unwrap();
    xc().current_dir(dir.path())
        .args(["-x", "broken.tar", "restore", "--dry-run"])
        .assert()
        .code(4)
        .stderr(contains("numeric field"));
    assert!(!dir.path().join("restore").exists());
}

#[test]
fn json_dry_run_has_a_stable_plan_schema() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("input.txt"), b"data").unwrap();
    let output = xc()
        .current_dir(dir.path())
        .args(["--dry-run", "--json", "input.txt", "out.tar"])
        .assert()
        .success()
        .get_output()
        .stderr
        .clone();
    let text = String::from_utf8(output).unwrap();
    let json_start = text.find('{').expect("JSON plan in stderr");
    let plan: serde_json::Value = serde_json::from_str(&text[json_start..]).unwrap();
    assert_eq!(plan["schema_version"], "xc.dry-run.v1");
    assert_eq!(plan["validated"], true);
    assert_eq!(plan["mode"], "create");
    assert_eq!(plan["operation"]["destination"], "out.tar");
}
