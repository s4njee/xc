//! Comic-book archives are ZIP, 7z and RAR under other names, so the work is
//! in the suffix tables rather than in any reader.

use assert_cmd::Command;
use predicates::str::contains;
use std::fs;
use std::path::Path;
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

fn pages(dir: &Path) {
    let pages = dir.join("pages");
    fs::create_dir(&pages).unwrap();
    fs::write(pages.join("001.txt"), b"page one\n").unwrap();
    fs::write(pages.join("002.txt"), b"page two\n").unwrap();
}

/// The bug this fixes: `--output book.cbz` wrote a zstd stream to a file called
/// `.cbz`. Reading already worked, because the container is sniffed from the
/// magic bytes; only the destination side was wrong, and only on `pack` —
/// the classic surface used a different suffix table and got it right.
#[test]
fn comic_destinations_write_the_container_the_name_promises() {
    let dir = tempdir().unwrap();
    pages(dir.path());

    for (name, magic) in [
        ("book.cbz", &b"PK\x03\x04"[..]),
        ("book.cb7", &b"7z\xbc\xaf"[..]),
    ] {
        // Both surfaces must agree about what the name means.
        for args in [
            vec!["pack", "pages", "--output", name],
            vec!["-c", "pages", name],
        ] {
            let _ = fs::remove_file(dir.path().join(name));
            xc().current_dir(dir.path()).args(&args).assert().success();
            let bytes = fs::read(dir.path().join(name)).unwrap();
            assert!(
                bytes.starts_with(magic),
                "{args:?} wrote {:02x?}, not a {name}",
                &bytes[..4.min(bytes.len())]
            );
        }
        // And it reads back.
        let out = format!("out-{name}");
        xc().current_dir(dir.path())
            .args(["unpack", name, "--output", &out])
            .assert()
            .success();
        assert_eq!(
            fs::read(dir.path().join(&out).join("pages/001.txt")).unwrap(),
            b"page one\n"
        );
    }
}

/// Reading is by content, so the extension never has to be right.
#[test]
fn comic_archives_are_read_by_content() {
    let dir = tempdir().unwrap();
    pages(dir.path());
    xc().current_dir(dir.path())
        .args(["pack", "pages", "--output", "real.zip"])
        .assert()
        .success();
    fs::copy(dir.path().join("real.zip"), dir.path().join("book.cbz")).unwrap();
    // A .cbz that is really a 7z, and a .cb7 that is really a zip, both read.
    fs::copy(
        dir.path().join("real.zip"),
        dir.path().join("mislabelled.cb7"),
    )
    .unwrap();

    for name in ["book.cbz", "mislabelled.cb7"] {
        xc().current_dir(dir.path())
            .args(["list", name])
            .assert()
            .success()
            .stdout(contains("pages/001.txt"));
    }
}

/// `.cbr` is RAR, so it inherits RAR's permanent restriction.
#[test]
fn cbr_creation_is_refused_like_rar() {
    let dir = tempdir().unwrap();
    pages(dir.path());
    for args in [
        vec!["pack", "pages", "--output", "book.cbr"],
        vec!["-c", "pages", "book.cbr"],
    ] {
        xc().current_dir(dir.path())
            .args(&args)
            .assert()
            .code(1)
            .stderr(contains("proprietary"));
    }
    assert!(!dir.path().join("book.cbr").exists());
}

/// An ISO is named rather than called unrecognized, even though xc has no
/// reader for it. Detection is by extension: the volume descriptor is 32 KB
/// into the file, well past what the format sniffer reads.
#[test]
fn iso_is_named_rather_than_called_unrecognized() {
    let dir = tempdir().unwrap();
    // Enough of an ISO to be one: the descriptor at 32769, and nothing xc
    // would mistake for another format at the start.
    let mut image = vec![0u8; 40_960];
    image[32768..32774].copy_from_slice(b"\x01CD001");
    fs::write(dir.path().join("disc.iso"), &image).unwrap();

    for command in ["list", "check", "info"] {
        let stderr = xc()
            .current_dir(dir.path())
            .args([command, "disc.iso"])
            .assert()
            .code(4)
            .get_output()
            .stderr
            .clone();
        let text = String::from_utf8_lossy(&stderr).to_string();
        assert!(text.contains("ISO disc image"), "{command}: {text}");
        assert!(!text.contains("unrecognized"), "{command}: {text}");
    }
}
