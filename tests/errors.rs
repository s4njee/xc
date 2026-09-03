//! S9: a failed read should say which archive, what went wrong, and what to do
//! next — and must not change the exit codes callers script against.

use assert_cmd::Command;
use predicates::str::contains;
use std::fs;
use std::path::Path;
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

/// Pack a tree big enough that truncating it lands inside member data rather
/// than in the header, then return the archive's size.
fn pack(dir: &Path, name: &str) -> u64 {
    let tree = dir.join("tree");
    if !tree.exists() {
        fs::create_dir(&tree).unwrap();
        fs::write(tree.join("a.txt"), b"hello\n").unwrap();
        // Incompressible, so the archive keeps a body to cut through.
        let filler: Vec<u8> = (0..300_000u32)
            .map(|i| (i.wrapping_mul(2654435761) >> 13) as u8)
            .collect();
        fs::write(tree.join("b.bin"), filler).unwrap();
    }
    xc().current_dir(dir)
        .args(["tree", name])
        .assert()
        .success();
    fs::metadata(dir.join(name)).unwrap().len()
}

fn truncate(dir: &Path, from: &str, to: &str) {
    let bytes = fs::read(dir.join(from)).unwrap();
    fs::write(dir.join(to), &bytes[..bytes.len() * 2 / 3]).unwrap();
}

/// Truncation is reported as truncation, on every codec, naming the archive.
#[test]
fn truncated_archives_are_named_and_identified_as_incomplete() {
    let dir = tempdir().unwrap();
    for name in ["g.tar", "g.tar.zst", "g.tar.gz", "g.tar.xz", "g.tar.bz2"] {
        let cut = format!("cut-{name}");
        pack(dir.path(), name);
        truncate(dir.path(), name, &cut);

        let output = xc()
            .current_dir(dir.path())
            .args(["check", &cut])
            .assert()
            .failure()
            .get_output()
            .stderr
            .clone();
        let text = String::from_utf8_lossy(&output).to_string();
        assert!(
            text.contains(&cut),
            "{name}: the message must name the archive:\n{text}"
        );
        assert!(
            text.contains("ends early"),
            "{name}: truncation should be reported as truncation:\n{text}"
        );
        assert!(
            text.contains("copy or download it again"),
            "{name}: the message should say what to do next:\n{text}"
        );
    }
}

/// Damage is distinguished from truncation, and does not suggest waiting for
/// a transfer that already finished.
#[test]
fn damaged_archives_are_distinguished_from_truncated_ones() {
    let dir = tempdir().unwrap();
    let size = pack(dir.path(), "g.tar.zst");
    let mut bytes = fs::read(dir.path().join("g.tar.zst")).unwrap();
    let middle = (size / 2) as usize;
    bytes[middle..middle + 24].fill(b'Z');
    fs::write(dir.path().join("bad.tar.zst"), &bytes).unwrap();

    xc().current_dir(dir.path())
        .args(["check", "bad.tar.zst"])
        .assert()
        .failure()
        .stderr(contains("bad.tar.zst"))
        .stderr(contains("archive is damaged"))
        .stderr(contains("cannot be repaired"));
}

/// The staging tree is an implementation detail, and is deleted by the time
/// anyone reads the error. It must not be what the message points at.
#[test]
fn extraction_failures_do_not_name_the_staging_tree() {
    let dir = tempdir().unwrap();
    pack(dir.path(), "g.tar.zst");
    truncate(dir.path(), "g.tar.zst", "cut.tar.zst");

    let output = xc()
        .current_dir(dir.path())
        .args(["unpack", "cut.tar.zst", "--output", "out"])
        .assert()
        .failure()
        .get_output()
        .stderr
        .clone();
    let text = String::from_utf8_lossy(&output).to_string();
    assert!(
        !text.contains(".xc-stage-"),
        "the staging path leaked into the error:\n{text}"
    );
    assert!(text.contains("cut.tar.zst"), "{text}");
    // Unpack can usefully suggest `check`; `check` cannot suggest itself.
    assert!(text.contains("xc check"), "{text}");
}

/// The message names the path the user typed, not the first parent that
/// happened to be missing.
#[test]
fn missing_archive_names_the_path_the_user_typed() {
    let dir = tempdir().unwrap();
    for command in ["check", "list", "info", "unpack"] {
        xc().current_dir(dir.path())
            .args([command, "no/such/dir/missing.tar.zst"])
            .assert()
            .failure()
            .stderr(contains("no/such/dir/missing.tar.zst"));
    }
}

/// Exit codes are a scripting contract. S9 changed wording only.
#[test]
fn read_failure_exit_codes_are_unchanged() {
    let dir = tempdir().unwrap();
    pack(dir.path(), "g.tar.zst");
    truncate(dir.path(), "g.tar.zst", "cut.tar.zst");
    pack(dir.path(), "g.tar");
    truncate(dir.path(), "g.tar", "cut.tar");
    fs::write(dir.path().join("plain.txt"), b"not an archive at all\n").unwrap();

    // Codec failure mid-stream is I/O (3); a container that will not parse is
    // a format error (4). Both predate S9.
    xc().current_dir(dir.path())
        .args(["check", "cut.tar.zst"])
        .assert()
        .code(3);
    xc().current_dir(dir.path())
        .args(["check", "cut.tar"])
        .assert()
        .code(4);
    xc().current_dir(dir.path())
        .args(["unpack", "plain.txt", "--output", "out"])
        .assert()
        .code(4);
    xc().current_dir(dir.path())
        .args(["check", "absent.tar.zst"])
        .assert()
        .code(3);
}

/// A corrupt archive's diagnostics are built from its own bytes. They must not
/// be able to write escape sequences to the terminal.
#[test]
fn diagnostics_from_archive_bytes_are_terminal_safe() {
    let dir = tempdir().unwrap();
    let size = pack(dir.path(), "g.tar.bz2");
    let mut bytes = fs::read(dir.path().join("g.tar.bz2")).unwrap();
    let middle = (size / 2) as usize;
    bytes[middle..middle + 24].fill(0x1b);
    fs::write(dir.path().join("esc.tar.bz2"), &bytes).unwrap();

    let output = xc()
        .current_dir(dir.path())
        .args(["check", "esc.tar.bz2"])
        .assert()
        .failure()
        .get_output()
        .stderr
        .clone();
    let text = String::from_utf8_lossy(&output).to_string();
    assert!(
        !text.contains('\u{1b}'),
        "an escape character reached the terminal:\n{text:?}"
    );
    for line in text.lines() {
        assert!(
            line.chars().count() < 400,
            "a single diagnostic line ran to {} characters",
            line.chars().count()
        );
    }
}

/// RAR is recognized on purpose and read by nobody.
///
/// Saying "unrecognized archive format" about a file that is plainly a RAR
/// sends the reader looking for a corrupt download. The exit code stays 4, the
/// same as the message it replaces, because callers already branch on that.
#[test]
fn rar_is_named_rather_than_called_unrecognized() {
    let dir = tempdir().unwrap();
    // RAR 4 and RAR 5 share this prefix; RAR 5 appends 0x01 0x00.
    fs::write(dir.path().join("v4.rar"), b"Rar!\x1a\x07\x00padding-here").unwrap();
    fs::write(dir.path().join("v5.rar"), b"Rar!\x1a\x07\x01\x00padding").unwrap();
    // Detection is by content, so the extension is irrelevant.
    fs::write(dir.path().join("nameless"), b"Rar!\x1a\x07\x01\x00padding").unwrap();

    for name in ["v4.rar", "v5.rar", "nameless"] {
        for command in ["list", "check", "info"] {
            let output = xc()
                .current_dir(dir.path())
                .args([command, name])
                .assert()
                .code(4)
                .get_output()
                .stderr
                .clone();
            let text = String::from_utf8_lossy(&output).to_string();
            assert!(
                text.contains("RAR archive"),
                "{command} {name} should name the format: {text}"
            );
            assert!(
                !text.contains("unrecognized"),
                "{command} {name} still calls a known format unrecognized: {text}"
            );
            // The message points somewhere that can actually read it.
            assert!(text.contains("unar") && text.contains("7z x"), "{text}");
        }
    }
}
