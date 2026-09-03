//! Read-only RAR.
//!
//! The fixture is built here rather than checked in as bytes. Nothing may
//! legally *compress* RAR — every RAR crate is extraction-only for that reason
//! — but the container is documented and storing a file verbatim needs no
//! compression, so a valid RAR5 archive can be assembled directly. This one
//! was verified against RARLAB's own `unrar 7.23`, which lists and extracts it.

use assert_cmd::Command;
use predicates::str::contains;
use std::fs;
use std::path::Path;
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

/// RAR5 variable-length integer: 7 bits per byte, high bit continues.
fn vint(mut n: u64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let byte = (n & 0x7F) as u8;
        n >>= 7;
        out.push(byte | if n > 0 { 0x80 } else { 0 });
        if n == 0 {
            return out;
        }
    }
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// One RAR5 block: CRC over everything from the size field onwards.
fn block(header_type: u64, header_flags: u64, body: &[u8], data_size: Option<u64>) -> Vec<u8> {
    let mut payload = vint(header_type);
    payload.extend(vint(header_flags));
    if let Some(size) = data_size {
        payload.extend(vint(size));
    }
    payload.extend_from_slice(body);
    let size = vint(payload.len() as u64);
    let mut crc_input = size.clone();
    crc_input.extend_from_slice(&payload);
    let mut out = crc32(&crc_input).to_le_bytes().to_vec();
    out.extend(size);
    out.extend(payload);
    out
}

/// A RAR5 archive whose members are stored, not compressed.
fn rar5(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = b"Rar!\x1a\x07\x01\x00".to_vec();
    out.extend(block(1, 0, &vint(0), None)); // main archive header
    for (name, data) in entries {
        let name_bytes = name.as_bytes();
        let mut body = vint(0x0002 | 0x0004); // unix mtime and CRC present
        body.extend(vint(data.len() as u64)); // unpacked size
        body.extend(vint(0x20)); // attributes
        body.extend(1_788_000_000u32.to_le_bytes());
        body.extend(crc32(data).to_le_bytes());
        body.extend(vint(0)); // RAR 5.0, method 0 = store
        body.extend(vint(3)); // host OS: Unix
        body.extend(vint(name_bytes.len() as u64));
        body.extend_from_slice(name_bytes);
        out.extend(block(2, 0x0002, &body, Some(data.len() as u64)));
        out.extend_from_slice(data);
    }
    out.extend(block(5, 0, &vint(0), None)); // end of archive
    out
}

fn fixture(dir: &Path) -> (Vec<u8>, Vec<u8>) {
    let small = b"hello from a rar\n".to_vec();
    let big: Vec<u8> = (0..=255u8).cycle().take(4096).collect();
    let archive = rar5(&[("notes.txt", &small), ("dir/inner.bin", &big)]);
    fs::write(dir.join("made.rar"), &archive).unwrap();
    (small, big)
}

/// Reading a RAR goes through xc's own member handling, so the round trip has
/// to be byte-exact like any other format.
#[test]
fn rar_lists_and_extracts() {
    let dir = tempdir().unwrap();
    let (small, big) = fixture(dir.path());

    xc().current_dir(dir.path())
        .args(["list", "made.rar"])
        .assert()
        .success()
        .stdout(contains("notes.txt"))
        .stdout(contains("dir/inner.bin"));

    xc().current_dir(dir.path())
        .args(["check", "made.rar"])
        .assert()
        .success();

    xc().current_dir(dir.path())
        .args(["unpack", "made.rar", "--output", "out"])
        .assert()
        .success();
    assert_eq!(fs::read(dir.path().join("out/notes.txt")).unwrap(), small);
    assert_eq!(fs::read(dir.path().join("out/dir/inner.bin")).unwrap(), big);
}

/// Detection is by content, so an extensionless RAR is still a RAR.
#[test]
fn rar_is_detected_without_its_extension() {
    let dir = tempdir().unwrap();
    fixture(dir.path());
    fs::rename(dir.path().join("made.rar"), dir.path().join("nameless")).unwrap();

    xc().current_dir(dir.path())
        .args(["list", "nameless"])
        .assert()
        .success()
        .stdout(contains("notes.txt"));
}

/// `info` reports the totals from the headers, without decoding.
#[test]
fn rar_info_reports_totals() {
    let dir = tempdir().unwrap();
    let (small, big) = fixture(dir.path());
    xc().current_dir(dir.path())
        .args(["info", "made.rar", "--json"])
        .assert()
        .success()
        .stdout(contains("\"format\": \"rar\""))
        .stdout(contains("\"members\": 2"))
        .stdout(contains(format!(
            "\"logical_size\": {}",
            small.len() + big.len()
        )));
}

/// Creation is impossible, not merely unimplemented, and the message says so
/// once rather than warning about a codec first.
#[test]
fn rar_creation_is_refused_on_both_surfaces() {
    let dir = tempdir().unwrap();
    fs::create_dir(dir.path().join("src")).unwrap();
    fs::write(dir.path().join("src/a.txt"), b"x").unwrap();

    for args in [
        vec!["pack", "src", "--output", "out.rar"],
        vec!["-c", "src", "out.rar"],
    ] {
        let stderr = xc()
            .current_dir(dir.path())
            .args(&args)
            .assert()
            .code(1)
            .get_output()
            .stderr
            .clone();
        let text = String::from_utf8_lossy(&stderr).to_string();
        assert!(text.contains("proprietary"), "{args:?}: {text}");
        // One answer, not a codec warning followed by a refusal.
        assert!(
            !text.contains("using zstd"),
            "{args:?} warned about a codec before refusing: {text}"
        );
    }
    assert!(!dir.path().join("out.rar").exists());
}

/// Path escapes are refused for RAR exactly as for tar: member bytes are
/// written through xc's own sanitizer rather than by the foreign extractor.
#[test]
fn rar_path_escapes_are_refused() {
    let dir = tempdir().unwrap();
    let archive = rar5(&[("../escaped.txt", b"nope")]);
    fs::write(dir.path().join("evil.rar"), &archive).unwrap();

    xc().current_dir(dir.path())
        .args(["unpack", "evil.rar", "--output", "out"])
        .assert()
        .failure()
        .code(4);
    assert!(!dir.path().join("escaped.txt").exists());
    assert!(!dir.path().parent().unwrap().join("escaped.txt").exists());
}

/// What `xc check` can and cannot say about a damaged RAR.
///
/// Corrupted headers and member data are caught — unrar verifies each member's
/// CRC. **Truncation before a header boundary is not**: `RARReadHeaderEx`
/// reports running out of data as a clean end of archive, indistinguishable
/// from a real one, so the archive lists as empty and `check` passes. RARLAB's
/// own `unrar` knows better and says "Unexpected end of archive"; that
/// distinction is not exposed through the library API.
///
/// Pinned so the limitation is visible rather than discovered, and so a future
/// crate version that *does* surface it makes this test fail and get fixed.
#[test]
fn rar_corruption_is_caught_but_truncation_is_not() {
    let dir = tempdir().unwrap();
    let (small, big) = fixture(dir.path());
    let whole = fs::read(dir.path().join("made.rar")).unwrap();

    // Flipping bytes inside the stored data is detected.
    let mut damaged = whole.clone();
    for byte in damaged.iter_mut().skip(60).take(20) {
        *byte ^= 0xFF;
    }
    fs::write(dir.path().join("bad.rar"), &damaged).unwrap();
    xc().current_dir(dir.path())
        .args(["check", "bad.rar"])
        .assert()
        .code(4);

    // Truncation is not, and this is the documented gap.
    fs::write(dir.path().join("cut.rar"), &whole[..40]).unwrap();
    xc().current_dir(dir.path())
        .args(["check", "cut.rar"])
        .assert()
        .success();

    // The intact archive is unaffected by either of those being written.
    assert!(small.len() + big.len() > 0);
    xc().current_dir(dir.path())
        .args(["check", "made.rar"])
        .assert()
        .success();
}
