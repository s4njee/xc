use assert_cmd::Command;
use std::fs;
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

fn seed(dir: &std::path::Path) {
    let folder = dir.join("folder");
    fs::create_dir_all(folder.join("sub")).unwrap();
    fs::write(folder.join("keep.txt"), b"keep\n").unwrap();
    fs::write(folder.join("skip.log"), b"skip\n").unwrap();
    fs::write(folder.join("sub/nested.txt"), b"nested\n").unwrap();
}

#[test]
fn exclude_glob_skips_matching_entries() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    xc().current_dir(dir.path())
        .args(["--exclude", "*.log", "folder", "out.tar.zst"])
        .assert()
        .success();
    let listing = xc()
        .current_dir(dir.path())
        .args(["-l", "out.tar.zst"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let listing = String::from_utf8_lossy(&listing);
    assert!(listing.contains("keep.txt"), "{listing}");
    assert!(!listing.contains("skip.log"), "{listing}");
}

#[test]
fn exclude_from_file() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    fs::write(dir.path().join("excludes"), "# comment\n*.log\n\n").unwrap();
    xc().current_dir(dir.path())
        .args(["--exclude-from", "excludes", "folder", "out.tar.zst"])
        .assert()
        .success();
    let listing = xc()
        .current_dir(dir.path())
        .args(["-l", "out.tar.zst"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let listing = String::from_utf8_lossy(&listing);
    assert!(listing.contains("keep.txt"), "{listing}");
    assert!(!listing.contains("skip.log"), "{listing}");
}

#[test]
fn extract_exclude() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    xc().current_dir(dir.path())
        .args(["folder", "out.tar.zst"])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["-x", "--exclude", "*.log", "out.tar.zst", "restore"])
        .assert()
        .success();
    assert!(dir.path().join("restore/folder/keep.txt").exists());
    assert!(!dir.path().join("restore/folder/skip.log").exists());
}

#[test]
fn chdir_resolves_sources_and_dest() {
    let dir = tempdir().unwrap();
    let work = dir.path().join("work");
    fs::create_dir(&work).unwrap();
    seed(&work);
    xc().current_dir(dir.path())
        .args(["-C", "work", "folder", "out.tar.zst"])
        .assert()
        .success();
    assert!(work.join("out.tar.zst").is_file());
    assert!(!dir.path().join("out.tar.zst").exists());
}

#[test]
fn strip_components_on_extract() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    xc().current_dir(dir.path())
        .args(["folder", "out.tar.zst"])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["-x", "--strip-components", "1", "out.tar.zst", "restore"])
        .assert()
        .success();
    assert!(dir.path().join("restore/keep.txt").exists());
    assert!(dir.path().join("restore/sub/nested.txt").exists());
    assert!(!dir.path().join("restore/folder/keep.txt").exists());
}

#[test]
fn verbose_lists_entry_names_on_stderr() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let stderr = xc()
        .current_dir(dir.path())
        .args(["-v", "--exclude", "*.log", "folder", "out.tar.zst"])
        .assert()
        .success()
        .get_output()
        .stderr
        .clone();
    let stderr = String::from_utf8_lossy(&stderr);
    assert!(stderr.contains("keep.txt"), "{stderr}");
    assert!(!stderr.contains("skip.log"), "{stderr}");
}

#[test]
fn verbose_verbose_adds_sizes() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let out = xc()
        .current_dir(dir.path())
        .args(["-vv", "folder", "out.tar.zst"])
        .assert()
        .success()
        .get_output()
        .stderr
        .clone();
    let stderr = String::from_utf8_lossy(&out);
    assert!(
        stderr
            .lines()
            .any(|l| l.contains('\t') && l.contains("keep.txt")),
        "{stderr}"
    );
}

#[test]
fn quiet_suppresses_verbose() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    xc().current_dir(dir.path())
        .args(["-q", "-v", "folder", "out.tar.zst"])
        .assert()
        .success()
        .stderr("");
}

#[test]
fn list_vv_includes_sizes() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    xc().current_dir(dir.path())
        .args(["folder", "out.tar.zst"])
        .assert()
        .success();
    let out = xc()
        .current_dir(dir.path())
        .args(["-l", "-vv", "out.tar.zst"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let stdout = String::from_utf8_lossy(&out);
    assert!(
        stdout
            .lines()
            .any(|l| l.contains('\t') && l.contains("keep.txt")),
        "{stdout}"
    );
}

#[test]
fn one_arg_archive_requires_an_explicit_unpack() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    xc().current_dir(dir.path())
        .args(["folder", "out.tar.zst"])
        .assert()
        .success();
    fs::remove_dir_all(dir.path().join("folder")).unwrap();
    xc().current_dir(dir.path())
        .args(["out.tar.zst"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("xc unpack out.tar.zst"));
    assert!(!dir.path().join("folder").exists());
}

#[test]
fn remove_requires_force_off_tty() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    xc().current_dir(dir.path())
        .args(["--remove", "folder", "out.tar.zst"])
        .assert()
        .code(1)
        .stderr(predicates::str::contains("--remove requires --force"));
    assert!(dir.path().join("folder/keep.txt").exists());
}

#[test]
fn remove_with_force_deletes_sources() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    xc().current_dir(dir.path())
        .args(["--remove", "--force", "folder", "out.tar.zst"])
        .assert()
        .success();
    assert!(dir.path().join("out.tar.zst").is_file());
    assert!(!dir.path().join("folder").exists());
}

#[test]
fn strip_and_exclude_together() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    xc().current_dir(dir.path())
        .args(["folder", "out.tar.zst"])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args([
            "-x",
            "--strip-components",
            "1",
            "--exclude",
            "*.log",
            "out.tar.zst",
            "restore",
        ])
        .assert()
        .success();
    assert!(dir.path().join("restore/keep.txt").exists());
    assert!(!dir.path().join("restore/skip.log").exists());
}
