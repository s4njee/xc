//! U9: the default restore puts `photos/` back as `photos/`.
//!
//! If a derived destination's archive holds exactly one top-level folder,
//! that folder becomes the destination (the aunpack rule) and the top
//! component is stripped on the way in. Anything else — multiple tops, a
//! lone file, or a path the user typed — restores exactly as before.

use assert_cmd::Command;
use std::fs;
use std::path::Path;
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

fn seed_photos(dir: &Path) {
    let photos = dir.join("photos");
    fs::create_dir(&photos).unwrap();
    fs::write(photos.join("a.jpg"), "a\n").unwrap();
    fs::write(photos.join("b.txt"), "b\n").unwrap();
}

/// `xc pack photos/` then move the source aside, so the derived destination
/// is free — the shape the story is about.
fn packed(dir: &Path, archive: &str) {
    xc().current_dir(dir)
        .args(["pack", "photos", "--output", archive])
        .assert()
        .success();
    fs::rename(dir.join("photos"), dir.join("photos-src")).unwrap();
}

/// The core promise: the default restore of the default pack puts `photos/`
/// back as `photos/`, not `photos/photos/`.
#[test]
fn pack_then_unpack_lands_back_in_place() {
    let dir = tempdir().unwrap();
    seed_photos(dir.path());
    packed(dir.path(), "photos.tar.zst");

    let asserted = xc()
        .current_dir(dir.path())
        .args(["unpack", "photos.tar.zst"])
        .assert()
        .success();
    let stderr = String::from_utf8_lossy(&asserted.get_output().stderr).to_string();
    assert!(stderr.contains("to photos"), "{stderr}");
    assert_eq!(fs::read(dir.path().join("photos/a.jpg")).unwrap(), b"a\n");
    assert_eq!(fs::read(dir.path().join("photos/b.txt")).unwrap(), b"b\n");
    assert!(
        !dir.path().join("photos/photos").exists(),
        "nested one level too deep"
    );
}

/// The archive stem is not imposed on the content: a renamed archive still
/// restores the folder that is actually inside.
#[test]
fn renamed_archive_restores_content_name() {
    let dir = tempdir().unwrap();
    seed_photos(dir.path());
    packed(dir.path(), "photos.tar.zst");
    fs::rename(
        dir.path().join("photos.tar.zst"),
        dir.path().join("backup-2026.tar.zst"),
    )
    .unwrap();

    xc().current_dir(dir.path())
        .args(["unpack", "backup-2026.tar.zst"])
        .assert()
        .success();
    assert_eq!(fs::read(dir.path().join("photos/a.jpg")).unwrap(), b"a\n");
    assert!(
        !dir.path().join("backup-2026").exists(),
        "stem imposed on content"
    );
}

/// Multiple top-level entries keep the isolated directory named after the
/// archive, exactly as before.
#[test]
fn multi_top_keeps_isolated() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("a")).unwrap();
    fs::create_dir(dir.path().join("b")).unwrap();
    fs::write(dir.path().join("a/f.txt"), "1\n").unwrap();
    fs::write(dir.path().join("b/g.txt"), "2\n").unwrap();
    xc().current_dir(dir.path())
        .args(["pack", "a", "b", "--output", "multi.tar.zst"])
        .assert()
        .success();

    xc().current_dir(dir.path())
        .args(["unpack", "multi.tar.zst"])
        .assert()
        .success();
    assert_eq!(fs::read(dir.path().join("multi/a/f.txt")).unwrap(), b"1\n");
    assert_eq!(fs::read(dir.path().join("multi/b/g.txt")).unwrap(), b"2\n");
}

/// A single top-level file keeps the isolated directory too.
#[test]
fn single_file_keeps_isolated() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("lone.txt"), "3\n").unwrap();
    xc().current_dir(dir.path())
        .args(["pack", "lone.txt", "--output", "lone.tar.zst"])
        .assert()
        .success();

    xc().current_dir(dir.path())
        .args(["unpack", "lone.tar.zst"])
        .assert()
        .success();
    assert_eq!(fs::read(dir.path().join("lone/lone.txt")).unwrap(), b"3\n");
}

/// A path the user typed is literal: no stripping, no cleverness.
#[test]
fn explicit_output_is_literal() {
    let dir = tempdir().unwrap();
    seed_photos(dir.path());
    packed(dir.path(), "photos.tar.zst");

    xc().current_dir(dir.path())
        .args(["unpack", "photos.tar.zst", "--output", "custom"])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("custom/photos/a.jpg")).unwrap(),
        b"a\n"
    );
}

/// `--here` is literal as well.
#[test]
fn here_is_literal() {
    let dir = tempdir().unwrap();
    seed_photos(dir.path());
    packed(dir.path(), "photos.tar.zst");

    let here = dir.path().join("h");
    fs::create_dir(&here).unwrap();
    fs::copy(
        dir.path().join("photos.tar.zst"),
        here.join("photos.tar.zst"),
    )
    .unwrap();
    xc().current_dir(&here)
        .args(["unpack", "photos.tar.zst", "--here"])
        .assert()
        .success();
    assert_eq!(fs::read(here.join("photos/a.jpg")).unwrap(), b"a\n");
}

/// The classic surface never takes the smart destination: its positional
/// destination is a path the user typed.
#[test]
fn classic_positional_dest_is_literal() {
    let dir = tempdir().unwrap();
    seed_photos(dir.path());
    packed(dir.path(), "photos.tar.zst");

    xc().current_dir(dir.path())
        .args(["-x", "photos.tar.zst", "out"])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("out/photos/a.jpg")).unwrap(),
        b"a\n"
    );
}

/// A taken smart destination is the existing collision error, not a silent
/// overwrite — the U10 prompt will soften this later.
#[test]
fn taken_smart_dest_errors() {
    let dir = tempdir().unwrap();
    seed_photos(dir.path());
    xc().current_dir(dir.path())
        .args(["pack", "photos", "--output", "photos.tar.zst"])
        .assert()
        .success();
    // `photos/` still exists: the smart destination is taken.
    let asserted = xc()
        .current_dir(dir.path())
        .args(["unpack", "photos.tar.zst"])
        .assert()
        .failure();
    assert_eq!(asserted.get_output().status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&asserted.get_output().stderr).to_string();
    assert!(stderr.contains("already exists"), "{stderr}");
    assert!(stderr.contains("photos-2"), "{stderr}");
}

/// `--dry-run` prints the same plan line the real run prints first.
#[test]
fn dry_run_prints_plan_line() {
    let dir = tempdir().unwrap();
    seed_photos(dir.path());
    packed(dir.path(), "photos.tar.zst");

    let asserted = xc()
        .current_dir(dir.path())
        .args(["unpack", "photos.tar.zst", "--dry-run"])
        .assert()
        .success();
    let stderr = String::from_utf8_lossy(&asserted.get_output().stderr).to_string();
    assert!(
        stderr.contains("plan: unpack photos.tar.zst → photos/"),
        "{stderr}"
    );
    assert!(
        stderr.contains("(the archive's one top-level folder)"),
        "{stderr}"
    );
    assert!(!dir.path().join("photos").exists(), "dry run wrote");
}

/// `unpack --dry-run --json` carries the rule for every destination kind.
#[test]
fn dry_run_json_has_destination_rule() {
    let dir = tempdir().unwrap();
    seed_photos(dir.path());
    packed(dir.path(), "photos.tar.zst");

    let rule = |args: &[&str]| {
        let asserted = xc().current_dir(dir.path()).args(args).assert().success();
        let stderr = String::from_utf8_lossy(&asserted.get_output().stderr).to_string();
        let start = stderr.find('{').expect("JSON plan in stderr");
        let plan: serde_json::Value = serde_json::from_str(&stderr[start..]).unwrap();
        plan["operation"]["destination_rule"]
            .as_str()
            .expect("rule field")
            .to_string()
    };

    assert_eq!(
        rule(&["unpack", "photos.tar.zst", "--dry-run", "--json"]),
        "single-top-dir"
    );
    assert_eq!(
        rule(&[
            "unpack",
            "photos.tar.zst",
            "--dry-run",
            "--json",
            "--output",
            "custom"
        ]),
        "explicit"
    );

    // A multi-top archive takes the isolated rule.
    fs::create_dir(dir.path().join("a")).unwrap();
    fs::write(dir.path().join("a/f.txt"), "1\n").unwrap();
    xc().current_dir(dir.path())
        .args(["pack", "photos-src/a.jpg", "a", "--output", "multi.tar.zst"])
        .assert()
        .success();
    assert_eq!(
        rule(&["unpack", "multi.tar.zst", "--dry-run", "--json"]),
        "isolated"
    );
}

/// xc's own manifest members live at the `.xc/` top level; they are
/// bookkeeping, not a second top folder, so a `--manifest` archive still
/// takes the smart destination.
#[test]
fn manifest_archive_still_takes_smart_dest() {
    let dir = tempdir().unwrap();
    seed_photos(dir.path());
    xc().current_dir(dir.path())
        .args(["--manifest", "photos", "m.tar", "-q"])
        .assert()
        .success();
    fs::rename(dir.path().join("photos"), dir.path().join("photos-src")).unwrap();

    xc().current_dir(dir.path())
        .args(["unpack", "m.tar"])
        .assert()
        .success();
    assert_eq!(fs::read(dir.path().join("photos/a.jpg")).unwrap(), b"a\n");
    assert!(!dir.path().join("m").exists());
}

/// The zip member table feeds the same decision.
#[test]
fn zip_single_top_takes_smart_dest() {
    let dir = tempdir().unwrap();
    seed_photos(dir.path());
    xc().current_dir(dir.path())
        .args(["--zip", "photos", "z.zip", "-q"])
        .assert()
        .success();
    fs::rename(dir.path().join("photos"), dir.path().join("photos-src")).unwrap();

    xc().current_dir(dir.path())
        .args(["unpack", "z.zip"])
        .assert()
        .success();
    assert_eq!(fs::read(dir.path().join("photos/a.jpg")).unwrap(), b"a\n");
    assert!(!dir.path().join("z").exists());
}

/// The 7z member table feeds the same decision.
#[test]
fn sevenz_single_top_takes_smart_dest() {
    let dir = tempdir().unwrap();
    seed_photos(dir.path());
    xc().current_dir(dir.path())
        .args(["--7z", "-3", "-T1", "photos", "s.7z", "-q"])
        .assert()
        .success();
    fs::rename(dir.path().join("photos"), dir.path().join("photos-src")).unwrap();

    xc().current_dir(dir.path())
        .args(["unpack", "s.7z"])
        .assert()
        .success();
    assert_eq!(fs::read(dir.path().join("photos/a.jpg")).unwrap(), b"a\n");
    assert!(!dir.path().join("s").exists());
}

/// A real `tar -C d -cf x.tar .` dot archive with several tops at root
/// keeps the isolated destination. Skipped where no `tar` exists.
#[test]
fn system_tar_dot_archive_stays_isolated() {
    if std::process::Command::new("tar")
        .arg("--version")
        .output()
        .is_err()
    {
        return;
    }
    let dir = tempdir().unwrap();
    let src = dir.path().join("d");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("a.txt"), "a\n").unwrap();
    fs::write(src.join("b.txt"), "b\n").unwrap();
    let status = std::process::Command::new("tar")
        .current_dir(dir.path())
        .args(["-C", "d", "-cf", "bomb.tar", "."])
        .env("COPYFILE_DISABLE", "1")
        .status()
        .expect("run tar");
    if !status.success() {
        return;
    }
    xc().current_dir(dir.path())
        .args(["unpack", "bomb.tar"])
        .assert()
        .success();
    assert_eq!(fs::read(dir.path().join("bomb/a.txt")).unwrap(), b"a\n");
}

/// A dot-prefixed single top (`tar -C d -cf x.tar .` over one folder)
/// restores as the folder itself: the leading `./` counts as the first
/// stripped component, so the top is not doubled. Skipped where no `tar`
/// exists.
#[test]
fn system_tar_dot_single_top_restores_as_itself() {
    if std::process::Command::new("tar")
        .arg("--version")
        .output()
        .is_err()
    {
        return;
    }
    let dir = tempdir().unwrap();
    let inner = dir.path().join("d/photos");
    fs::create_dir_all(&inner).unwrap();
    fs::write(inner.join("a.txt"), "a\n").unwrap();
    let status = std::process::Command::new("tar")
        .current_dir(dir.path())
        .args(["-C", "d", "-cf", "single.tar", "."])
        .env("COPYFILE_DISABLE", "1")
        .status()
        .expect("run tar");
    if !status.success() {
        return;
    }
    xc().current_dir(dir.path())
        .args(["unpack", "single.tar"])
        .assert()
        .success();
    assert_eq!(fs::read(dir.path().join("photos/a.txt")).unwrap(), b"a\n");
    assert!(!dir.path().join("photos/photos").exists());
    assert!(!dir.path().join("single").exists());
}
