use assert_cmd::Command;
use predicates::str::contains;
use std::fs;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::Path;
use std::process::Command as StdCommand;
use std::time::{Duration, SystemTime};
use tempfile::tempdir;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

fn command_exists(program: &str, arg: &str) -> bool {
    StdCommand::new(program)
        .arg(arg)
        .output()
        .map(|output| output.status.success())
        .unwrap_or(false)
}

fn seed_folder(dir: &Path) {
    let folder = dir.join("folder");
    fs::create_dir(&folder).unwrap();
    fs::write(folder.join("hello.txt"), b"hello zip\n").unwrap();
    fs::create_dir(folder.join("sub")).unwrap();
    fs::write(folder.join("sub/nested.txt"), b"nested\n").unwrap();
    #[cfg(unix)]
    {
        let executable = folder.join("run.sh");
        fs::write(&executable, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        symlink("hello.txt", folder.join("hello-link")).unwrap();
    }
}

#[test]
fn round_trip_zip() {
    let dir = tempdir().unwrap();
    seed_folder(dir.path());
    xc().current_dir(dir.path())
        .args(["--zip", "--level", "3", "folder", "out.zip"])
        .assert()
        .success();

    xc().current_dir(dir.path())
        .args(["-l", "out.zip"])
        .assert()
        .success()
        .stdout(contains("hello.txt"));
    xc().current_dir(dir.path())
        .args(["-t", "out.zip"])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["-x", "out.zip", "restore"])
        .assert()
        .success();

    let restored = dir.path().join("restore/folder");
    assert_eq!(
        fs::read(restored.join("hello.txt")).unwrap(),
        b"hello zip\n"
    );
    assert_eq!(
        fs::read(restored.join("sub/nested.txt")).unwrap(),
        b"nested\n"
    );
    #[cfg(unix)]
    {
        assert_eq!(
            fs::read_link(restored.join("hello-link")).unwrap(),
            std::path::PathBuf::from("hello.txt")
        );
        assert_eq!(
            fs::metadata(restored.join("run.sh")).unwrap().mode() & 0o777,
            0o755
        );
    }
}

#[test]
fn zip_round_trips_mtime_at_its_two_second_precision() {
    let dir = tempdir().unwrap();
    let folder = dir.path().join("folder");
    fs::create_dir(&folder).unwrap();
    let input = folder.join("dated.txt");
    fs::write(&input, b"dated\n").unwrap();
    // ZIP's DOS timestamp granularity is two seconds; use an aligned value.
    let expected = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    fs::File::open(&input)
        .unwrap()
        .set_times(fs::FileTimes::new().set_modified(expected))
        .unwrap();

    xc().current_dir(dir.path())
        .args(["--zip", "folder", "out.zip"])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["-x", "out.zip", "restore"])
        .assert()
        .success();

    let restored = fs::metadata(dir.path().join("restore/folder/dated.txt"))
        .unwrap()
        .modified()
        .unwrap();
    assert_eq!(
        restored
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs(),
        1_700_000_000
    );
}

#[test]
fn infer_zip_from_extension_and_magic() {
    let dir = tempdir().unwrap();
    seed_folder(dir.path());
    xc().current_dir(dir.path())
        .args(["folder", "out.zip"])
        .assert()
        .success();
    fs::rename(dir.path().join("out.zip"), dir.path().join("archive.data")).unwrap();

    xc().current_dir(dir.path())
        .args(["-l", "archive.data"])
        .assert()
        .success()
        .stdout(contains("nested.txt"));
    fs::remove_dir_all(dir.path().join("folder")).unwrap();
    xc().current_dir(dir.path())
        .args(["unpack", "archive.data"])
        .assert()
        .success();
    // U9: one top-level folder restores as itself, whatever the archive is
    // called — the stem is not imposed on the content.
    assert_eq!(
        fs::read(dir.path().join("folder/hello.txt")).unwrap(),
        b"hello zip\n"
    );
}

#[test]
fn xc_zip_opens_with_unzip() {
    if !command_exists("unzip", "-v") {
        eprintln!("skipping: unzip is not on PATH");
        return;
    }
    let dir = tempdir().unwrap();
    seed_folder(dir.path());
    xc().current_dir(dir.path())
        .args(["--zip", "folder", "out.zip"])
        .assert()
        .success();

    let status = StdCommand::new("unzip")
        .args(["-q", "out.zip", "-d", "system-restore"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    assert_eq!(
        fs::read(dir.path().join("system-restore/folder/hello.txt")).unwrap(),
        b"hello zip\n"
    );
}

#[test]
fn system_zip_opens_with_xc() {
    if !command_exists("zip", "-v") {
        eprintln!("skipping: zip is not on PATH");
        return;
    }
    let dir = tempdir().unwrap();
    seed_folder(dir.path());
    let status = StdCommand::new("zip")
        .args(["-qr", "system.zip", "folder"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(status.success());

    xc().current_dir(dir.path())
        .args(["-x", "system.zip", "from-system"])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("from-system/folder/hello.txt")).unwrap(),
        b"hello zip\n"
    );
}

#[test]
fn zip_slip_rolls_back_staged_members() {
    let dir = tempdir().unwrap();
    let archive = dir.path().join("evil.zip");
    let file = fs::File::create(&archive).unwrap();
    let mut writer = ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    writer.start_file("ok.txt", options).unwrap();
    std::io::Write::write_all(&mut writer, b"staged").unwrap();
    writer.start_file("../../escape.txt", options).unwrap();
    std::io::Write::write_all(&mut writer, b"evil").unwrap();
    writer.finish().unwrap();
    let restore = dir.path().join("restore");
    fs::create_dir(&restore).unwrap();
    fs::write(restore.join("sentinel"), b"keep me").unwrap();

    xc().current_dir(dir.path())
        .args(["-x", "evil.zip", "restore"])
        .assert()
        .failure()
        .stderr(contains("refusing to extract"));
    assert!(!restore.join("ok.txt").exists());
    assert!(!dir.path().join("escape.txt").exists());
    assert_eq!(fs::read(restore.join("sentinel")).unwrap(), b"keep me");
}

#[test]
fn duplicate_members_are_rejected_before_any_restore_write_or_test_success() {
    let dir = tempdir().unwrap();
    let archive = dir.path().join("duplicate.zip");
    let file = fs::File::create(&archive).unwrap();
    let mut writer = ZipWriter::new(file);
    let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    writer.start_file("first.txt", options).unwrap();
    std::io::Write::write_all(&mut writer, b"first").unwrap();
    writer.start_file("FIRST.TXT", options).unwrap();
    std::io::Write::write_all(&mut writer, b"second").unwrap();
    writer.finish().unwrap();
    let restore = dir.path().join("restore");
    fs::create_dir(&restore).unwrap();

    xc().current_dir(dir.path())
        .args(["-x", "duplicate.zip", "restore"])
        .assert()
        .failure()
        .stderr(contains("collides with another member"));
    assert!(!restore.join("first.txt").exists());
    xc().current_dir(dir.path())
        .args(["-t", "duplicate.zip"])
        .assert()
        .failure()
        .stderr(contains("collides with another member"));
}

#[test]
fn zip_keeps_existing_paths_by_default() {
    let dir = tempdir().unwrap();
    seed_folder(dir.path());
    xc().current_dir(dir.path())
        .args(["--zip", "folder", "out.zip"])
        .assert()
        .success();
    let existing = dir.path().join("restore/folder/hello.txt");
    fs::create_dir_all(existing.parent().unwrap()).unwrap();
    fs::write(&existing, b"local").unwrap();

    xc().current_dir(dir.path())
        .args(["-x", "out.zip", "restore"])
        .assert()
        .code(2)
        .stderr(contains("existing file kept"));
    assert_eq!(fs::read(&existing).unwrap(), b"local");
    xc().current_dir(dir.path())
        .args(["-x", "--overwrite", "out.zip", "restore"])
        .assert()
        .success();
    assert_eq!(fs::read(&existing).unwrap(), b"hello zip\n");
}
