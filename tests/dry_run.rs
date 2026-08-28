use assert_cmd::Command;
use predicates::str::contains;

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
        .stderr(contains("did you mean `xc -x folder`"));
}

#[test]
fn one_arg_archive_is_extract_plan() {
    let mut cmd = Command::cargo_bin("xc").unwrap();
    cmd.args(["backup.tar.zst", "--dry-run"]);
    cmd.assert()
        .success()
        .stderr(contains("mode:      extract"))
        .stderr(contains("archive:   backup.tar.zst"));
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
