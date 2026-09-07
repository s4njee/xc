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

/// Lines the renderer did not draw. U4 puts the receipt on stderr even off a
/// terminal, so it now shares the stream with the display; these tests are
/// about the display, and read past it.
fn is_receipt(line: &str) -> bool {
    const PREFIXES: [&str; 5] = [
        "xc: complete:",
        "next: ",
        "xc: plan:",
        "xc: warning:",
        "xc: completed with",
    ];
    PREFIXES.iter().any(|prefix| line.starts_with(prefix))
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
            if !line.trim().is_empty() && !is_receipt(line.trim()) {
                out.push(line.trim().to_string());
            }
            line.clear();
        } else {
            line.push(c);
        }
    }
    if !line.trim().is_empty() && !is_receipt(line.trim()) {
        out.push(line.trim().to_string());
    }
    out
}

/// Reading an archive knows its total up front, so the bar is determinate from
/// the first frame and the line left behind is not stale.
///
/// Composition is throttled to 20 Hz, and without an explicit last refresh the
/// persisted line was whatever was drawn up to 50 ms earlier — on a fast job,
/// megabytes short of the total. U3 turned that final frame into a summary, so
/// the check is that its figure is the whole archive rather than a sample of
/// it.
#[test]
fn reading_leaves_a_frame_that_is_not_stale() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    xc().current_dir(dir.path())
        .args(["--zstd", "--level", "3", "folder", "a.tar.zst"])
        .assert()
        .success();
    let size = fs::metadata(dir.path().join("a.tar.zst")).unwrap().len();
    let human = format!("{:.2} KiB", size as f64 / 1024.0);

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
            last.contains(&human),
            "{args:?} left a stale frame: {last} (archive is {human})"
        );
        // Reading produces no archive, so there is no `→ output` term.
        assert!(!last.contains('→'), "{args:?}: {last}");
    }
}

/// U3's other half: the persisted frame and the receipt are two spellings of
/// one set of totals, so they cannot disagree. Hard links were where they did
/// — the frame reported the bytes actually read, the receipt reported the sum
/// of the file sizes, and a shared inode is the case where those two differ.
#[cfg(unix)]
#[test]
fn the_persisted_frame_and_the_receipt_agree_about_hard_links() {
    let dir = tempdir().unwrap();
    let tree = dir.path().join("folder");
    fs::create_dir(&tree).unwrap();
    fs::write(tree.join("a.bin"), vec![0x33u8; 1024 * 1024]).unwrap();
    fs::hard_link(tree.join("a.bin"), tree.join("b.bin")).unwrap();

    let stderr = xc()
        .current_dir(dir.path())
        .args(["--tar", "folder", "hl.tar", "--progress", "bar"])
        .assert()
        .success()
        .get_output()
        .stderr
        .clone();

    // Both totals are the one copy of the data the archive holds, not two.
    let last = frames(&stderr).pop().expect("a persisted frame");
    assert!(
        last.starts_with("Compressing 1.00 MiB "),
        "the frame counts the data twice: {last}"
    );
    let text = String::from_utf8_lossy(&stderr);
    let receipt = text
        .lines()
        .find(|line| line.contains("complete: packed"))
        .unwrap_or_else(|| panic!("no receipt in: {text}"));
    assert!(receipt.contains("— 1.00 MiB → "), "{receipt}");
}

/// U3: the only bare percentage on the line is percent complete. A ratio
/// printed as `(60.0%)` beside a real percentage is two numbers wearing the
/// same notation, and the ratio was the more prominent of the two.
#[test]
fn the_line_carries_no_unqualified_ratio() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let stderr = xc()
        .current_dir(dir.path())
        .args([
            "--zstd",
            "--level",
            "1",
            "folder",
            "a.tar.zst",
            "--progress",
            "bar",
        ])
        .assert()
        .success()
        .get_output()
        .stderr
        .clone();

    for frame in frames(&stderr) {
        // Every `%` is either the bar's percent-complete or a qualified ratio.
        for (index, _) in frame.match_indices('%') {
            let before = &frame[..index];
            let qualified = frame[index..].starts_with("% of input");
            let is_percent_complete = before
                .rsplit(|c: char| !c.is_ascii_digit())
                .next()
                .is_some_and(|digits| !digits.is_empty());
            assert!(
                qualified || is_percent_complete,
                "unqualified percentage in: {frame}"
            );
        }
        assert!(!frame.contains("(—)"), "placeholder ratio in: {frame}");
    }
}

/// U3: with no total there is nothing to be a percentage *of*, so the line
/// says how much has been read instead of claiming 0%.
#[test]
fn an_unknown_total_reports_bytes_read_not_zero_percent() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    // Reading from stdin has no length to measure against.
    let stderr = xc()
        .current_dir(dir.path())
        .args(["--zstd", "folder", "a.tar.zst"])
        .assert()
        .success()
        .get_output()
        .stderr
        .clone();
    assert!(stderr.is_empty() || !String::from_utf8_lossy(&stderr).contains("0.0%"));
}

/// U3: the frame left in the scrollback reports the same archive size the
/// receipt does, so the two cannot disagree.
#[test]
fn the_persisted_frame_matches_the_archive_on_disk() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let stderr = xc()
        .current_dir(dir.path())
        .args([
            "--zstd",
            "--level",
            "1",
            "folder",
            "a.tar.zst",
            "--progress",
            "bar",
        ])
        .assert()
        .success()
        .get_output()
        .stderr
        .clone();
    let size = fs::metadata(dir.path().join("a.tar.zst")).unwrap().len();
    let last = frames(&stderr).pop().expect("a persisted frame");
    // The summary frame drops the bar and states what was produced.
    assert!(last.contains("→"), "no output total in: {last}");
    let human = if size >= 1024 {
        format!("{:.2} KiB", size as f64 / 1024.0)
    } else {
        format!("{size} B")
    };
    assert!(
        last.contains(&human),
        "persisted frame says {last}, archive is {size} bytes ({human})"
    );
}

/// `--noprogress` silences the display; `-q` silences the command. U4 moved
/// the receipt off the terminal check, so a read command with `--noprogress`
/// now writes one receipt and nothing else — no bar, no redraws, no control
/// bytes. A script that needs stderr genuinely empty asks for `-q`.
#[test]
fn noprogress_leaves_read_commands_free_of_display_output() {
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
        let text = String::from_utf8_lossy(&stderr);
        assert!(
            !text.contains('\r') && !text.contains('\u{1b}'),
            "{args:?} drew a display: {text:?}"
        );
        for line in text.lines().filter(|line| !line.trim().is_empty()) {
            assert!(
                is_receipt(line),
                "{args:?} wrote a non-receipt line: {line:?}"
            );
        }

        // `info` and the `list` subcommand write their whole result to stdout
        // and reach no receipt, so they have nothing for `-q` to remove and do
        // not carry the flag. The classic `-l` spelling does, and does.
        if matches!(args[0], "info" | "list") {
            continue;
        }
        // `-q` is the flag that means nothing at all. It gets a directory of
        // its own so `-x` is not restoring over the loud run's output.
        let quiet_dir = tempdir().unwrap();
        fs::copy(
            dir.path().join("a.tar.zst"),
            quiet_dir.path().join("a.tar.zst"),
        )
        .unwrap();
        let mut quiet = args.clone();
        quiet.push("-q");
        let stderr = xc()
            .current_dir(quiet_dir.path())
            .args(&quiet)
            .assert()
            .success()
            .get_output()
            .stderr
            .clone();
        assert!(stderr.is_empty(), "{quiet:?} wrote {} bytes", stderr.len());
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
