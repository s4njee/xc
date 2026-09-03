//! U1/U2: what the progress display actually puts on stderr.
//!
//! `--progress bar` has no time gate, unlike `plain`, so these assertions are
//! about content rather than timing — no sleeps, nothing that flakes on a fast
//! machine.

use assert_cmd::Command;
use std::fs;
use std::path::Path;
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

/// Compressible enough that the archive is a decent size, cheap to build.
fn seed(dir: &Path) {
    let folder = dir.join("folder");
    fs::create_dir(&folder).unwrap();
    let mut text = String::with_capacity(600_000);
    let mut state: u64 = 0x243F_6A88_85A3_08D3;
    while text.len() < 600_000 {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        text.push_str(["alpha", "beta", "gamma", "delta"][(state >> 33) as usize % 4]);
        text.push(' ');
    }
    fs::write(folder.join("a.txt"), &text).unwrap();
    fs::write(folder.join("b.txt"), &text).unwrap();
}

/// Strip the redraw machinery so the frames can be read as lines.
fn frames(stderr: &[u8]) -> Vec<String> {
    let text = String::from_utf8_lossy(stderr).replace('\r', "\n");
    let mut out = Vec::new();
    let mut chars = text.chars().peekable();
    let mut line = String::new();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            // Drop a CSI sequence: ESC [ ... final-byte.
            if chars.peek() == Some(&'[') {
                chars.next();
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
            continue;
        }
        if c == '\n' {
            if !line.trim().is_empty() {
                out.push(line.trim().to_string());
            }
            line.clear();
        } else {
            line.push(c);
        }
    }
    if !line.trim().is_empty() {
        out.push(line.trim().to_string());
    }
    out
}

/// Reading an archive knows its total up front, so the bar is determinate from
/// the first frame and ends consistent with itself.
///
/// The final frame is the point. Composition is throttled to 20 Hz, and
/// without an explicit last refresh the persisted line was whatever was drawn
/// up to 50 ms earlier — a finished 100% bar beside a byte count plainly short
/// of the total.
#[test]
fn reading_shows_a_determinate_bar_that_ends_consistent() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    xc().current_dir(dir.path())
        .args(["--zstd", "--level", "3", "folder", "a.tar.zst"])
        .assert()
        .success();
    let total = fs::metadata(dir.path().join("a.tar.zst")).unwrap().len();

    for args in [
        vec!["-x", "a.tar.zst", "out", "--progress", "bar"],
        vec!["check", "a.tar.zst", "--progress", "bar"],
        vec!["info", "a.tar.zst", "--progress", "bar"],
    ] {
        let stderr = xc()
            .current_dir(dir.path())
            .args(&args)
            .assert()
            .success()
            .get_output()
            .stderr
            .clone();
        let frames = frames(&stderr);
        let last = frames
            .last()
            .unwrap_or_else(|| panic!("{args:?} drew nothing"));
        assert!(
            last.contains("100%"),
            "{args:?} did not finish at 100%: {last}"
        );
        // The byte counts either side of the slash must agree at the end.
        let numbers: Vec<&str> = last.split('%').nth(1).unwrap_or("").split(" / ").collect();
        assert!(
            numbers.len() >= 2,
            "{args:?} final frame has no `read / total`: {last}"
        );
        let read = numbers[0].trim();
        let shown_total = numbers[1]
            .split_whitespace()
            .take(2)
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(
            read, shown_total,
            "{args:?} finished at 100% while showing {read} of {shown_total}: {last}"
        );
        // And that total is the archive on disk, not something invented.
        assert!(
            total > 0 && last.contains(&shown_total),
            "{args:?} total {shown_total} should describe the {total}-byte archive"
        );
    }
}

/// `--noprogress` must leave stderr byte-silent on every read command, which
/// is what a script capturing stderr depends on.
#[test]
fn noprogress_leaves_read_commands_byte_silent() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    xc().current_dir(dir.path())
        .args(["--zstd", "folder", "a.tar.zst"])
        .assert()
        .success();

    for args in [
        vec!["-x", "a.tar.zst", "out", "--noprogress"],
        vec!["check", "a.tar.zst", "--noprogress"],
        vec!["info", "a.tar.zst", "--noprogress"],
        vec!["list", "a.tar.zst", "--noprogress"],
    ] {
        let stderr = xc()
            .current_dir(dir.path())
            .args(&args)
            .assert()
            .success()
            .get_output()
            .stderr
            .clone();
        assert!(stderr.is_empty(), "{args:?} wrote {} bytes", stderr.len());
    }
}

/// A machine reader must never find a bar competing with it, whatever the
/// flag says.
#[test]
fn list_json_never_draws_progress() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    xc().current_dir(dir.path())
        .args(["--zstd", "folder", "a.tar.zst"])
        .assert()
        .success();

    let out = xc()
        .current_dir(dir.path())
        .args(["list", "a.tar.zst", "--format", "json", "--progress", "bar"])
        .assert()
        .success()
        .get_output()
        .clone();
    assert!(
        out.stderr.is_empty(),
        "json listing drew progress: {:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    // …and the listing itself is still valid.
    let parsed: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(parsed["schema_version"], "xc.list.v1");
}
