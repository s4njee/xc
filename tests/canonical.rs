use assert_cmd::Command;
use predicates::str::contains;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

fn seed(root: &Path, name: &str) -> PathBuf {
    let source = root.join(name);
    fs::create_dir(&source).unwrap();
    fs::write(source.join("hello.txt"), b"hello\n").unwrap();
    source
}

#[test]
fn pack_infers_single_source_and_unpack_restores_it_as_itself() {
    let dir = tempdir().unwrap();
    seed(dir.path(), "photos");

    xc().current_dir(dir.path())
        .args(["pack", "photos/"])
        .assert()
        .success();
    assert!(dir.path().join("photos.tar.zst").is_file());

    fs::remove_dir_all(dir.path().join("photos")).unwrap();
    xc().current_dir(dir.path())
        .args(["unpack", "photos.tar.zst"])
        .assert()
        .success();
    // U9: the archive's one top-level folder comes back as itself, not
    // nested under an isolated directory of the same name.
    assert_eq!(
        fs::read(dir.path().join("photos/hello.txt")).unwrap(),
        b"hello\n"
    );
    assert!(!dir.path().join("photos/photos").exists());
}

#[test]
fn pack_output_can_follow_sources_and_multi_source_name_is_deterministic() {
    let dir = tempdir().unwrap();
    seed(dir.path(), "one");
    seed(dir.path(), "two");
    let cwd_name = dir.path().file_name().unwrap().to_string_lossy();

    xc().current_dir(dir.path())
        .args(["pack", "one", "two"])
        .assert()
        .success();
    assert!(dir.path().join(format!("{cwd_name}.tar.zst")).is_file());

    xc().current_dir(dir.path())
        .args(["pack", "one", "--output", "chosen.tar.zst"])
        .assert()
        .success();
    assert!(dir.path().join("chosen.tar.zst").is_file());
}

#[test]
fn pack_accepts_a_positional_explicit_output() {
    let dir = tempdir().unwrap();
    seed(dir.path(), "source");

    xc().current_dir(dir.path())
        .args(["pack", "source", "destination.tar.zst"])
        .assert()
        .success();

    assert!(dir.path().join("destination.tar.zst").is_file());
}

#[test]
fn positional_pack_output_preserves_double_dash_literal_boundary() {
    let dir = tempdir().unwrap();
    seed(dir.path(), "-source");

    xc().current_dir(dir.path())
        .args(["pack", "--", "-source", "-destination.tar.zst"])
        .assert()
        .success();

    assert!(dir.path().join("-destination.tar.zst").is_file());
}

#[test]
fn inferred_pack_name_preserves_hidden_and_compound_source_names() {
    let dir = tempdir().unwrap();
    seed(dir.path(), ".photos.v1");
    xc().current_dir(dir.path())
        .args(["pack", ".photos.v1"])
        .assert()
        .success();
    assert!(dir.path().join(".photos.v1.tar.zst").is_file());
}

#[test]
fn double_dash_preserves_leading_dash_source_name() {
    let dir = tempdir().unwrap();
    seed(dir.path(), "-photos");

    xc().current_dir(dir.path())
        .args(["pack", "--", "-photos"])
        .assert()
        .success();
    assert!(dir.path().join("-photos.tar.zst").is_file());
}

#[test]
fn derived_pack_collision_fails_before_writing() {
    let dir = tempdir().unwrap();
    seed(dir.path(), "photos");
    fs::write(dir.path().join("photos.tar.zst"), b"keep me").unwrap();

    xc().current_dir(dir.path())
        .args(["pack", "photos"])
        .assert()
        .code(1)
        .stderr(contains("--output"));
    assert_eq!(
        fs::read(dir.path().join("photos.tar.zst")).unwrap(),
        b"keep me"
    );
}

#[test]
fn unpack_here_and_non_empty_destination_are_explicit() {
    let dir = tempdir().unwrap();
    seed(dir.path(), "source");
    xc().current_dir(dir.path())
        .args(["pack", "source", "--output", "payload.tar.zst"])
        .assert()
        .success();
    fs::remove_dir_all(dir.path().join("source")).unwrap();

    xc().current_dir(dir.path())
        .args(["unpack", "payload.tar.zst", "--output", "restored"])
        .assert()
        .success();
    assert!(dir.path().join("restored/source/hello.txt").is_file());

    fs::create_dir(dir.path().join("occupied")).unwrap();
    fs::write(dir.path().join("occupied/keep"), b"keep").unwrap();
    xc().current_dir(dir.path())
        .args(["unpack", "payload.tar.zst", "--output", "occupied"])
        .assert()
        .failure()
        .stderr(contains("non-empty"));
    assert_eq!(fs::read(dir.path().join("occupied/keep")).unwrap(), b"keep");

    xc().current_dir(dir.path())
        .args(["unpack", "payload.tar.zst", "--here"])
        .assert()
        .success();
    assert!(dir.path().join("source/hello.txt").is_file());
}

#[test]
fn profile_selects_a_compatible_format_and_explain_shows_the_resolution() {
    let dir = tempdir().unwrap();
    seed(dir.path(), "portable");

    xc().current_dir(dir.path())
        .args(["pack", "portable", "--profile", "portable"])
        .assert()
        .success();
    assert!(dir.path().join("portable.tar.gz").is_file());

    xc().current_dir(dir.path())
        .args([
            "pack",
            "portable",
            "--output",
            "small.tar.zst",
            "--profile",
            "small",
            "--explain",
            "--dry-run",
        ])
        .assert()
        .success()
        .stderr(contains("profile: small"))
        .stderr(contains("resolved: format tar.zst, level 19"));

    fs::write(dir.path().join("single.txt"), b"raw payload").unwrap();
    xc().current_dir(dir.path())
        .args(["pack", "single.txt", "--format", "zstd"])
        .assert()
        .success();
    assert!(dir.path().join("single.txt.zst").is_file());
    fs::remove_file(dir.path().join("single.txt")).unwrap();
    xc().current_dir(dir.path())
        .args(["unpack", "single.txt.zst"])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("single.txt")).unwrap(),
        b"raw payload"
    );

    seed(dir.path(), "second");
    xc().current_dir(dir.path())
        .args(["pack", "portable", "second", "--format", "zstd"])
        .assert()
        .failure()
        .stderr(contains("exactly one file"));
}

#[test]
fn check_and_help_examples_are_canonical_task_vocabulary() {
    let dir = tempdir().unwrap();
    seed(dir.path(), "checked");
    xc().current_dir(dir.path())
        .args(["pack", "checked"])
        .assert()
        .success();

    xc().current_dir(dir.path())
        .args(["check", "checked.tar.zst", "--json"])
        .assert()
        .success()
        .stdout(contains("xc.manifest.verify.v1"));

    xc().args(["help", "examples"])
        .assert()
        .success()
        .stdout(contains("xc pack photos/"))
        .stdout(contains("xc check photos.tar.zst"));
}

#[test]
fn parser_errors_offer_safe_task_oriented_recovery() {
    xc().args(["--definitely-not-an-option"])
        .assert()
        .failure()
        .stderr(contains("xc help examples"))
        .stderr(contains("xc pack SOURCE"));
}

#[test]
fn common_pack_mistakes_explain_the_safe_next_command() {
    let dir = tempdir().unwrap();
    seed(dir.path(), "photos");
    xc().current_dir(dir.path())
        .args(["pack", "photos"])
        .assert()
        .success();

    xc().current_dir(dir.path())
        .args(["pack", "photos.tar.zst", "--output", "restore"])
        .assert()
        .failure()
        .stderr(contains("reversed restore"))
        .stderr(contains("xc unpack photos.tar.zst --output restore"));
    assert!(!dir.path().join("restore").exists());

    xc().current_dir(dir.path())
        .args(["pack", "missing", "--output", "missing.tar.zst"])
        .assert()
        .failure()
        .stderr(contains("source path missing not found"))
        .stderr(contains("xc pack missing --output missing.tar.zst"));
    assert!(!dir.path().join("missing.tar.zst").exists());
}
