//! U8: archives made with `tar -cf x.tar .` restore.
//!
//! The most common tar idiom stores the sourced directory itself as a
//! `./` (bsdtar writes `.`) member. That entry names no member: a directory
//! there is the destination root, anything else named `.` is still refused.
//! All fixtures are built hermetically — a minimal tar/zip writer below —
//! except one case that shells out to the system `tar` for the real thing
//! (skipped where there is none).

use assert_cmd::Command;
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

/// Append a 512-byte ustar header plus zero or more data blocks.
fn tar_member(out: &mut Vec<u8>, name: &str, dir: bool, data: &[u8], mtime: u64) {
    assert!(name.len() < 100, "test writer takes short names");
    let mut header = [0u8; 512];
    header[..name.len()].copy_from_slice(name.as_bytes());
    let field = |header: &mut [u8], range: std::ops::Range<usize>, value: &str| {
        let bytes = value.as_bytes();
        header[range.start..range.start + bytes.len()].copy_from_slice(bytes);
    };
    field(&mut header, 100..108, "0000755 ");
    if !dir {
        field(&mut header, 100..108, "0000644 ");
    }
    field(&mut header, 124..136, &format!("{:011o} ", data.len()));
    field(&mut header, 136..148, &format!("{:011o} ", mtime));
    header[156] = if dir { b'5' } else { b'0' };
    header[257..263].copy_from_slice(b"ustar ");
    // Checksum over the header with the checksum field itself blank.
    header[148..156].copy_from_slice(b"        ");
    let sum: u32 = header.iter().map(|b| *b as u32).sum();
    field(&mut header, 148..156, &format!("{sum:06o}\0 "));
    out.extend_from_slice(&header);
    out.extend_from_slice(data);
    while !out.len().is_multiple_of(512) {
        out.push(0);
    }
}

fn tar_end(out: &mut Vec<u8>) {
    out.extend_from_slice(&[0u8; 1024]);
}

/// `tar -C src -cf x.tar .` in miniature: a `./` root plus `./`-prefixed
/// files, the shape both GNU tar and bsdtar write.
fn dot_tar() -> Vec<u8> {
    let mut out = Vec::new();
    tar_member(&mut out, "./", true, &[], 1700000000);
    tar_member(&mut out, "./a.txt", false, b"hello\n", 1700000001);
    tar_member(&mut out, "./sub/b.txt", false, b"world\n", 1700000002);
    tar_end(&mut out);
    out
}

fn bit_crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for byte in data {
        crc ^= *byte as u32;
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// Minimal stored (uncompressed) zip with an explicit `./` directory entry.
/// No off-the-shelf archiver writes one — Info-ZIP and 7zz both strip it —
/// so the writer below pins a path no fixture tool can produce.
fn dot_zip() -> Vec<u8> {
    struct Entry {
        name: &'static str,
        data: &'static [u8],
    }
    let entries = [
        Entry {
            name: "./",
            data: b"",
        },
        Entry {
            name: "./a.txt",
            data: b"hello\n",
        },
        Entry {
            name: "b.txt",
            data: b"plain\n",
        },
    ];
    let mut out = Vec::new();
    let mut central = Vec::new();
    for entry in entries {
        let offset = out.len() as u32;
        let crc = bit_crc32(entry.data);
        let name = entry.name.as_bytes();
        let mut local = [0u8; 30];
        local[0..4].copy_from_slice(&0x0403_4B50u32.to_le_bytes());
        local[4..6].copy_from_slice(&20u16.to_le_bytes());
        local[8..10].copy_from_slice(&0u16.to_le_bytes());
        local[14..18].copy_from_slice(&crc.to_le_bytes());
        local[18..22].copy_from_slice(&(entry.data.len() as u32).to_le_bytes());
        local[22..26].copy_from_slice(&(entry.data.len() as u32).to_le_bytes());
        local[26..28].copy_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&local);
        out.extend_from_slice(name);
        out.extend_from_slice(entry.data);
        let mut c = [0u8; 46];
        c[0..4].copy_from_slice(&0x0201_4B50u32.to_le_bytes());
        c[4..6].copy_from_slice(&20u16.to_le_bytes());
        c[6..8].copy_from_slice(&20u16.to_le_bytes());
        c[16..20].copy_from_slice(&crc.to_le_bytes());
        c[20..24].copy_from_slice(&(entry.data.len() as u32).to_le_bytes());
        c[24..28].copy_from_slice(&(entry.data.len() as u32).to_le_bytes());
        c[28..30].copy_from_slice(&(name.len() as u16).to_le_bytes());
        c[42..46].copy_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(&c);
        central.extend_from_slice(name);
    }
    let central_start = out.len() as u32;
    out.extend_from_slice(&central);
    let mut end = [0u8; 22];
    end[0..4].copy_from_slice(&0x0605_4B50u32.to_le_bytes());
    end[8..10].copy_from_slice(&3u16.to_le_bytes());
    end[10..12].copy_from_slice(&3u16.to_le_bytes());
    end[12..16].copy_from_slice(&(central.len() as u32).to_le_bytes());
    end[16..20].copy_from_slice(&central_start.to_le_bytes());
    out.extend_from_slice(&end);
    out
}

fn write_fixture(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, bytes).unwrap();
    path
}

/// The default restore puts the content back without the `./` prefix, on
/// every surface: `unpack`, classic `-x`, `list`, `check`, and `info`.
#[test]
fn dot_root_restores_on_every_surface() {
    let dir = tempdir().unwrap();
    let archive = write_fixture(dir.path(), "bomb.tar", &dot_tar());

    // Job surface.
    xc().current_dir(dir.path())
        .args(["unpack", "bomb.tar", "--output", "restored"])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("restored/a.txt")).unwrap(),
        b"hello\n"
    );
    assert_eq!(
        fs::read(dir.path().join("restored/sub/b.txt")).unwrap(),
        b"world\n"
    );
    // No doubled directory: the content lands at the top level, not
    // nested under a literal `./` or a repeated folder.
    assert!(!dir.path().join("restored/sub/sub").exists());
    assert!(!dir.path().join("restored/a.txt/a.txt").exists());

    // Classic surface.
    xc().current_dir(dir.path())
        .args(["-x", "bomb.tar", "classic"])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("classic/a.txt")).unwrap(),
        b"hello\n"
    );

    // Looking inside agrees, with no blank line for the root itself.
    let list = xc()
        .current_dir(dir.path())
        .args(["list", "bomb.tar"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let list = String::from_utf8(list).unwrap();
    assert!(list.contains("a.txt"), "{list}");
    assert!(list.contains("sub/b.txt"), "{list}");
    assert!(
        !list.lines().any(|l| l.trim().is_empty()),
        "blank root line:\n{list}"
    );

    xc().current_dir(dir.path())
        .args(["check", &archive.to_string_lossy()])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["info", &archive.to_string_lossy()])
        .assert()
        .success();
}

/// A `./`-rooted archive made by the real system tar, not the miniature
/// writer. Skipped where no `tar` exists.
#[test]
fn system_tar_dot_archive_restores() {
    if std::process::Command::new("tar")
        .arg("--version")
        .output()
        .is_err()
    {
        return;
    }
    let dir = tempdir().unwrap();
    let src = dir.path().join("photos");
    fs::create_dir(&src).unwrap();
    fs::write(src.join("a.txt"), "hi\n").unwrap();
    let status = std::process::Command::new("tar")
        .current_dir(dir.path())
        .args(["-C", "photos", "-cf", "bomb.tar", "."])
        .env("COPYFILE_DISABLE", "1")
        .status()
        .expect("run tar");
    if !status.success() {
        return;
    }
    for args in [
        vec!["unpack", "bomb.tar", "--output", "restored"],
        vec!["-x", "bomb.tar", "classic"],
    ] {
        xc().current_dir(dir.path()).args(&args).assert().success();
    }
    assert_eq!(
        fs::read(dir.path().join("restored/a.txt")).unwrap(),
        b"hi\n"
    );
    assert_eq!(fs::read(dir.path().join("classic/a.txt")).unwrap(), b"hi\n");
    xc().current_dir(dir.path())
        .args(["list", "bomb.tar"])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["check", "bomb.tar"])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["info", "bomb.tar"])
        .assert()
        .success();
    // And the compressed twin the starting point names.
    let status = std::process::Command::new("tar")
        .current_dir(dir.path())
        .args(["-C", "photos", "-czf", "bomb.tgz", "."])
        .env("COPYFILE_DISABLE", "1")
        .status()
        .expect("run tar");
    if status.success() {
        xc().current_dir(dir.path())
            .args(["check", "bomb.tgz"])
            .assert()
            .success();
        xc().current_dir(dir.path())
            .args(["unpack", "bomb.tgz", "--output", "gz"])
            .assert()
            .success();
        assert_eq!(fs::read(dir.path().join("gz/a.txt")).unwrap(), b"hi\n");
    }
}

/// A zip with an explicit `./` entry restores, lists, and verifies.
#[test]
fn zip_dot_entry_restores() {
    let dir = tempdir().unwrap();
    write_fixture(dir.path(), "dot.zip", &dot_zip());
    xc().current_dir(dir.path())
        .args(["unpack", "dot.zip", "--output", "restored"])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("restored/a.txt")).unwrap(),
        b"hello\n"
    );
    assert_eq!(
        fs::read(dir.path().join("restored/b.txt")).unwrap(),
        b"plain\n"
    );
    let list = xc()
        .current_dir(dir.path())
        .args(["list", "dot.zip"])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let list = String::from_utf8(list).unwrap();
    assert!(!list.lines().any(|l| l.trim().is_empty()), "{list}");
    xc().current_dir(dir.path())
        .args(["check", "dot.zip"])
        .assert()
        .success();
    xc().current_dir(dir.path())
        .args(["info", "dot.zip"])
        .assert()
        .success();
}

/// A *file* named `.` is still refused, with the existing unsafe-path error
/// and exit code, on every read surface.
#[test]
fn file_named_dot_is_still_refused() {
    let dir = tempdir().unwrap();
    let mut out = Vec::new();
    tar_member(&mut out, ".", false, b"evil\n", 1700000000);
    tar_end(&mut out);
    write_fixture(dir.path(), "dot.tar", &out);

    for args in [
        vec!["unpack", "dot.tar", "--output", "restored"],
        vec!["-x", "dot.tar", "classic"],
        vec!["list", "dot.tar"],
        vec!["check", "dot.tar"],
        vec!["info", "dot.tar"],
    ] {
        let asserted = xc().current_dir(dir.path()).args(&args).assert().failure();
        assert_eq!(asserted.get_output().status.code(), Some(4), "{args:?}");
        let stderr = String::from_utf8_lossy(&asserted.get_output().stderr).to_string();
        assert!(stderr.contains("refusing to extract"), "{args:?}: {stderr}");
    }
    assert!(!dir.path().join("restored").exists());
    assert!(!dir.path().join("classic").exists());
}

/// `--strip-components=1` counts the leading `./`, matching bsdtar: the
/// first strip takes the dot, not the first real file.
#[test]
fn strip_components_counts_the_dot() {
    let dir = tempdir().unwrap();
    write_fixture(dir.path(), "bomb.tar", &dot_tar());
    xc().current_dir(dir.path())
        .args(["-x", "bomb.tar", "stripped", "--strip-components", "1"])
        .assert()
        .success();
    assert_eq!(
        fs::read(dir.path().join("stripped/a.txt")).unwrap(),
        b"hello\n"
    );
    assert_eq!(
        fs::read(dir.path().join("stripped/sub/b.txt")).unwrap(),
        b"world\n"
    );
}

/// An in-place restore of a dot archive writes straight into the
/// destination; the prevalidation pass agrees too.
#[test]
fn in_place_dot_restore_writes_through() {
    let dir = tempdir().unwrap();
    let archive = write_fixture(dir.path(), "bomb.tar", &dot_tar());
    let dest = dir.path().join("here");
    fs::create_dir(&dest).unwrap();
    xc().current_dir(dir.path())
        .arg("-x")
        .arg(&archive)
        .args(["--in-place", "-C", "here"])
        .assert()
        .success();
    assert_eq!(fs::read(dest.join("a.txt")).unwrap(), b"hello\n");
}
