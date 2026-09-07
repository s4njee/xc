//! U11: restore one thing, or read it, without the classic surface.
//!
//! `xc unpack ARCHIVE --only PATH...` takes exact names and include globs
//! alike; `xc cat ARCHIVE MEMBER` prints one member to stdout under the
//! A18 stream contract. The classic `--member` spelling keeps working.

use assert_cmd::Command;
use std::fs;
use std::path::Path;
use std::process::Command as StdCommand;
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

fn seed(dir: &Path) {
    let photos = dir.join("photos");
    fs::create_dir(&photos).unwrap();
    fs::write(photos.join("config.yml"), "cfg: 1\n").unwrap();
    fs::write(photos.join("a.jpg"), "img\n").unwrap();
    let sub = photos.join("sub");
    fs::create_dir(&sub).unwrap();
    fs::write(sub.join("b.yml"), "deep\n").unwrap();
    // Five validated members: photos, config.yml, a.jpg, sub, sub/b.yml.
    xc().current_dir(dir)
        .args(["pack", "photos", "--output", "photos.tar.zst"])
        .assert()
        .success();
    // Move the source aside so derived destinations are free.
    fs::rename(dir.join("photos"), dir.join("photos-src")).unwrap();
}

/// An exact `--only` restores just that member, under the smart
/// destination, with a receipt that says what it took out of what.
#[test]
fn only_exact_restores_one_of_many() {
    let dir = tempdir().unwrap();
    seed(dir.path());

    let asserted = xc()
        .current_dir(dir.path())
        .args(["unpack", "photos.tar.zst", "--only", "photos/config.yml"])
        .assert()
        .success();
    let stderr = String::from_utf8_lossy(&asserted.get_output().stderr).to_string();
    assert!(stderr.contains("restored 1 of 5 entries"), "{stderr}");
    assert!(stderr.contains("to photos"), "{stderr}");
    assert_eq!(
        fs::read(dir.path().join("photos/config.yml")).unwrap(),
        b"cfg: 1\n"
    );
    assert!(!dir.path().join("photos/a.jpg").exists());
    assert!(!dir.path().join("photos/photos").exists());
}

/// A glob `--only` restores every match, with an explicit destination.
#[test]
fn only_glob_restores_matches() {
    let dir = tempdir().unwrap();
    seed(dir.path());

    xc().current_dir(dir.path())
        .args([
            "unpack",
            "photos.tar.zst",
            "--only",
            "photos/*.yml",
            "--output",
            "ymld",
        ])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("ymld/photos/config.yml")).unwrap(),
        b"cfg: 1\n"
    );
    assert_eq!(
        fs::read(dir.path().join("ymld/photos/sub/b.yml")).unwrap(),
        b"deep\n"
    );
    assert!(!dir.path().join("ymld/photos/a.jpg").exists());
}

/// A missing exact name is an error before any write, as A13 requires.
#[test]
fn only_missing_exact_fails_without_writing() {
    let dir = tempdir().unwrap();
    seed(dir.path());

    let asserted = xc()
        .current_dir(dir.path())
        .args(["unpack", "photos.tar.zst", "--only", "photos/nope.txt"])
        .assert()
        .failure();
    assert_eq!(asserted.get_output().status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&asserted.get_output().stderr).to_string();
    assert!(
        stderr.contains("requested member 'photos/nope.txt' was not found"),
        "{stderr}"
    );
    assert!(!dir.path().join("photos").exists());
}

/// `--only` on a non-tar archive restores through the same machinery.
#[test]
fn only_works_for_zip() {
    let dir = tempdir().unwrap();
    let photos = dir.path().join("photos");
    fs::create_dir(&photos).unwrap();
    fs::write(photos.join("config.yml"), "cfg: 1\n").unwrap();
    fs::write(photos.join("a.jpg"), "img\n").unwrap();
    xc().current_dir(dir.path())
        .args(["--zip", "photos", "z.zip", "-q"])
        .assert()
        .success();
    fs::rename(dir.path().join("photos"), dir.path().join("photos-src")).unwrap();

    xc().current_dir(dir.path())
        .args([
            "unpack",
            "z.zip",
            "--only",
            "photos/a.jpg",
            "--output",
            "out",
        ])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("out/photos/a.jpg")).unwrap(),
        b"img\n"
    );
    assert!(!dir.path().join("out/photos/config.yml").exists());
}

/// `xc cat` writes exactly the member's bytes to stdout and nothing else.
#[test]
fn cat_prints_bytes_to_stdout_only() {
    let dir = tempdir().unwrap();
    seed(dir.path());

    let asserted = xc()
        .current_dir(dir.path())
        .args(["cat", "photos.tar.zst", "photos/config.yml"])
        .assert()
        .success();
    let out = asserted.get_output();
    assert_eq!(out.stdout, b"cfg: 1\n");
    assert!(
        !String::from_utf8_lossy(&out.stderr).contains("cfg: 1"),
        "member bytes leaked to stderr"
    );
}

/// A directory member is a usage error that names `--only`.
#[test]
fn cat_directory_names_only() {
    let dir = tempdir().unwrap();
    seed(dir.path());

    let asserted = xc()
        .current_dir(dir.path())
        .args(["cat", "photos.tar.zst", "photos/sub"])
        .assert()
        .failure();
    assert_eq!(asserted.get_output().status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&asserted.get_output().stderr).to_string();
    assert!(stderr.contains("--only"), "{stderr}");
}

/// Two members are a usage error that names `--only`.
#[test]
fn cat_two_members_names_only() {
    let dir = tempdir().unwrap();
    seed(dir.path());

    let asserted = xc()
        .current_dir(dir.path())
        .args(["cat", "photos.tar.zst", "photos/a.jpg", "photos/config.yml"])
        .assert()
        .failure();
    let stderr = String::from_utf8_lossy(&asserted.get_output().stderr).to_string();
    assert!(stderr.contains("--only"), "{stderr}");
}

/// A missing member is an error, not empty output.
#[test]
fn cat_missing_member_fails() {
    let dir = tempdir().unwrap();
    seed(dir.path());

    xc().current_dir(dir.path())
        .args(["cat", "photos.tar.zst", "nope.txt"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("was not found"));
}

/// The classic `--member` spelling keeps working.
#[test]
fn classic_member_still_works() {
    let dir = tempdir().unwrap();
    seed(dir.path());

    xc().current_dir(dir.path())
        .args([
            "-x",
            "--member",
            "photos/a.jpg",
            "photos.tar.zst",
            "restore",
        ])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("restore/photos/a.jpg")).unwrap(),
        b"img\n"
    );
}

/// Both spellings are in `xc help examples` …
#[test]
fn help_examples_names_both_spellings() {
    xc().args(["help", "examples"])
        .assert()
        .success()
        .stdout(predicates::str::contains("--only"))
        .stdout(predicates::str::contains("xc cat photos.tar.zst"))
        .stdout(predicates::str::contains("-x --member"));
}

/// … and `cat` is completable in all three shells.
#[test]
fn completions_cover_cat() {
    for file in [
        "docs/generated/xc.bash",
        "docs/generated/_xc",
        "docs/generated/xc.fish",
    ] {
        let text = fs::read_to_string(file).unwrap();
        assert!(text.contains("cat"), "{file} has no cat completion");
    }
}

// ---------------------------------------------------------------------------
// `xc cat` fails closed on the whole archive, the way `xc list` does.
//
// A tar is a one-shot stream, so `cat` used to stop decoding the moment it
// found the wanted member and never saw what came after it: an unsafe or
// duplicate member later in the archive was refused by `list` and `check` and
// waved through by `cat`.

/// Write one ustar member. A miniature of the fixture writer in
/// `tests/root_entry.rs`, because hostile names cannot come from `xc pack`.
fn tar_member(out: &mut Vec<u8>, name: &str, data: &[u8]) {
    assert!(name.len() < 100, "test writer takes short names");
    let mut header = [0u8; 512];
    header[..name.len()].copy_from_slice(name.as_bytes());
    let field = |header: &mut [u8], at: usize, value: &str| {
        let bytes = value.as_bytes();
        header[at..at + bytes.len()].copy_from_slice(bytes);
    };
    field(&mut header, 100, "0000644 ");
    field(&mut header, 124, &format!("{:011o} ", data.len()));
    field(&mut header, 136, &format!("{:011o} ", 1_700_000_000u64));
    header[156] = b'0';
    header[257..263].copy_from_slice(b"ustar ");
    // Checksum over the header with the checksum field itself blank.
    header[148..156].copy_from_slice(b"        ");
    let sum: u32 = header.iter().map(|b| *b as u32).sum();
    field(&mut header, 148, &format!("{sum:06o}\0 "));
    out.extend_from_slice(&header);
    out.extend_from_slice(data);
    while !out.len().is_multiple_of(512) {
        out.push(0);
    }
}

fn write_tar(dir: &Path, name: &str, members: &[(&str, &[u8])]) {
    let mut out = Vec::new();
    for (member, data) in members {
        tar_member(&mut out, member, data);
    }
    out.extend_from_slice(&[0u8; 1024]);
    fs::write(dir.join(name), out).unwrap();
}

/// An escaping member *after* the wanted one is refused, with `list`'s message
/// and `list`'s exit code, and nothing reaches stdout.
#[test]
fn cat_refuses_unsafe_member_later_in_the_tar() {
    let dir = tempdir().unwrap();
    write_tar(
        dir.path(),
        "unsafe.tar",
        &[("d/ok.txt", b"ok\n"), ("../evil.txt", b"evil\n")],
    );

    // The verdict `cat` has to match.
    let listed = xc()
        .current_dir(dir.path())
        .args(["list", "unsafe.tar"])
        .assert()
        .failure();
    assert_eq!(listed.get_output().status.code(), Some(4));

    let asserted = xc()
        .current_dir(dir.path())
        .args(["cat", "unsafe.tar", "d/ok.txt"])
        .assert()
        .failure();
    let out = asserted.get_output();
    assert_eq!(out.status.code(), Some(4));
    assert!(out.stdout.is_empty(), "member bytes escaped to stdout");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        stderr.contains("refusing to extract '../evil.txt': path contains '..'"),
        "{stderr}"
    );
    assert_eq!(
        stderr,
        String::from_utf8_lossy(&listed.get_output().stderr),
        "cat and list disagree about the same archive"
    );
}

/// Two members that normalize to one name are refused rather than answered
/// with either copy — `cat` used to stream the first, which tar's last-wins
/// rule makes doubly wrong.
#[test]
fn cat_refuses_duplicate_normalized_member() {
    let dir = tempdir().unwrap();
    write_tar(
        dir.path(),
        "dup.tar",
        &[("d/ok.txt", b"first\n"), ("./d/ok.txt", b"second\n")],
    );

    let asserted = xc()
        .current_dir(dir.path())
        .args(["cat", "dup.tar", "d/ok.txt"])
        .assert()
        .failure();
    let out = asserted.get_output();
    assert_eq!(out.status.code(), Some(4));
    assert!(out.stdout.is_empty(), "member bytes escaped to stdout");
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        stderr.contains("duplicate normalized archive member"),
        "{stderr}"
    );
}

/// Reading to the end of the archive does not cost a safe one its answer: an
/// early member still prints, and a missing name still says so.
#[test]
fn cat_still_prints_an_early_member_of_a_safe_tar() {
    let dir = tempdir().unwrap();
    write_tar(
        dir.path(),
        "safe.tar",
        &[("d/a.txt", b"aaa\n"), ("d/b.txt", b"bbb\n")],
    );

    let asserted = xc()
        .current_dir(dir.path())
        .args(["cat", "safe.tar", "d/a.txt"])
        .assert()
        .success();
    assert_eq!(asserted.get_output().stdout, b"aaa\n");

    xc().current_dir(dir.path())
        .args(["cat", "safe.tar", "d/nope.txt"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("was not found"));
}

/// A *solid* 7z decodes a whole block through one stream, so an entry that is
/// stepped over still has to be drained or the next member decodes garbage.
/// `xc`'s own writer emits non-solid archives, so this needs `7zz`; skip
/// cleanly when it is not installed.
#[test]
fn cat_reads_every_member_of_a_solid_sevenz() {
    let Some(bin) = sevenzz() else {
        eprintln!("skipping: no 7zz/7z on PATH");
        return;
    };
    let dir = tempdir().unwrap();
    let photos = dir.path().join("photos");
    fs::create_dir(&photos).unwrap();
    fs::write(photos.join("a.jpg"), b"aaa\n").unwrap();
    fs::write(photos.join("b.txt"), b"bbb\n").unwrap();
    fs::write(photos.join("c.md"), b"ccc\n").unwrap();
    // `-ms=on` is 7-Zip's default, but say it: the bug only shows up inside a
    // solid block, and a future default flip must not quietly retire this test.
    let packed = StdCommand::new(bin)
        .args(["a", "-bd", "-bso0", "-ms=on", "-mx=1", "solid.7z", "photos"])
        .current_dir(dir.path())
        .status()
        .unwrap();
    assert!(packed.success());

    for (member, want) in [
        ("photos/a.jpg", &b"aaa\n"[..]),
        ("photos/b.txt", &b"bbb\n"[..]),
        ("photos/c.md", &b"ccc\n"[..]),
    ] {
        let asserted = xc()
            .current_dir(dir.path())
            .args(["cat", "solid.7z", member])
            .assert()
            .success();
        assert_eq!(asserted.get_output().stdout, want, "{member}");
    }
}

/// `7zz`/`7z` if either is installed, as `tests/sevenz.rs` finds it.
fn sevenzz() -> Option<&'static str> {
    ["7zz", "7z"].into_iter().find(|bin| {
        StdCommand::new(bin)
            .arg("i")
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    })
}
