//! U15: a suggested command is a command — it pastes.
//!
//! Golden coverage for the four hostile shapes the acceptance names: a path
//! with a space, a single quote, a leading `-`, and a non-UTF-8 byte. The last
//! one cannot be spelled by any shell word, so the suggestion renders escaped
//! and says so instead of printing a command that silently names the wrong
//! file.
//!
//! Unix only. Every case asserts the exact text of a POSIX-shell suggestion --
//! `'my photos.tar.zst'`, `./-x`, `\xNN` escapes -- and three of them then run
//! the printed line through `sh` to prove it pastes. `shell::quote` has a
//! separate Windows form with different rules; a golden file for that belongs
//! next to it rather than inside this one.
#![cfg(unix)]

use assert_cmd::Command;
use std::fs;
use std::path::Path;
use tempfile::tempdir;

fn xc() -> Command {
    Command::cargo_bin("xc").unwrap()
}

fn stderr_of(cmd: &mut Command) -> (String, i32) {
    let output = cmd.output().expect("run xc");
    let code = output.status.code().unwrap_or(-1);
    (String::from_utf8_lossy(&output.stderr).to_string(), code)
}

/// The receipt's `next:` line quotes a spaced archive, and the printed line
/// pastes: running it through `sh` checks the archive it names.
#[test]
fn receipt_next_line_quotes_and_pastes() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("my photos");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("a.txt"), b"hi\n").unwrap();

    let (text, code) = stderr_of(xc().current_dir(dir.path()).args([
        "pack",
        "my photos/",
        "--output",
        "my photos.tar.zst",
    ]));
    assert_eq!(code, 0, "{text}");
    assert!(
        text.contains("next: xc check 'my photos.tar.zst'"),
        "receipt must quote the spaced archive:\n{text}"
    );

    // The suggestion pastes end to end: take the `next:` command from the
    // receipt, point it at this test binary, and run it through `sh`. If the
    // quoting split the path in two, `check` would fail on a missing archive
    // instead of succeeding. (The receipt spells it bare after `next: `, the
    // collision errors spell it in backticks; both must paste.)
    let line = text
        .lines()
        .find(|line| line.contains("next: xc check "))
        .expect("receipt has a next step")
        .to_string();
    let suggested = line[line.find("xc check ").expect("next names check")..].trim();
    assert_eq!(suggested, "xc check 'my photos.tar.zst'");
    let binary = assert_cmd::cargo::cargo_bin("xc");
    let pasted = suggested.replacen("xc", &format!("'{}'", binary.display()), 1);
    #[cfg(unix)]
    {
        let out = std::process::Command::new("sh")
            .current_dir(dir.path())
            .args(["-c", &pasted])
            .output()
            .expect("sh");
        assert!(
            out.status.success(),
            "pasted suggestion failed: {pasted:?}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
}

/// A derived pack collision names the free name and a runnable command, both
/// quoted, so the fix is a paste rather than a retype.
#[test]
fn derived_pack_collision_suggests_a_pastable_command() {
    let dir = tempdir().unwrap();
    let source = dir.path().join("my photos");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("a.txt"), b"hi\n").unwrap();
    let (first, code) = stderr_of(xc().current_dir(dir.path()).args(["pack", "my photos/"]));
    assert_eq!(code, 0, "{first}");

    let (text, code) = stderr_of(xc().current_dir(dir.path()).args(["pack", "my photos/"]));
    assert_ne!(code, 0, "the second pack must refuse:\n{text}");
    assert!(
        text.contains("destination 'my photos.tar.zst' already exists"),
        "collision names the quoted destination:\n{text}"
    );
    assert!(
        text.contains("(for example 'my photos-2.tar.zst')"),
        "collision names the quoted free name:\n{text}"
    );
    // A15: the suggested `--output` is the *free* name. Naming the taken one
    // produced a command that pasted cleanly and then failed with the
    // identical collision, which is the one thing a suggestion must not do.
    assert!(
        text.contains("`xc pack 'my photos/' --output 'my photos-2.tar.zst'`"),
        "suggestion must offer the free name:\n{text}"
    );
    // ... and the free name it offers really is what the next paste needs.
    assert!(
        !text.contains("my photos.tar.zst-2"),
        "the `-2` goes before the suffix, not after it:\n{text}"
    );

    // The claim is that it pastes *and works*, so run it. Asserting the
    // string alone is what let the broken suggestion ship.
    #[cfg(unix)]
    {
        let start = text.find("or run `").expect("collision suggests a command") + "or run `".len();
        let end = start + text[start..].find('`').expect("suggestion is closed");
        let suggested = &text[start..end];
        let binary = assert_cmd::cargo::cargo_bin("xc");
        let pasted = suggested.replacen("xc", &format!("'{}'", binary.display()), 1);
        let out = std::process::Command::new("sh")
            .current_dir(dir.path())
            .args(["-c", &pasted])
            .output()
            .expect("sh");
        assert!(
            out.status.success(),
            "pasted collision fix failed: {pasted:?}\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(
            dir.path().join("my photos-2.tar.zst").is_file(),
            "the pasted fix must write the free name"
        );
    }
}

/// A single quote inside a path uses the standard `'\''` escape, and the
/// whole suggestion still pastes as one word.
#[test]
fn missing_source_with_a_single_quote_suggests_escaped() {
    let dir = tempdir().unwrap();
    let (text, code) = stderr_of(
        xc().current_dir(dir.path())
            .args(["pack", "o'clock/missing.txt"]),
    );
    assert_ne!(code, 0, "{text}");
    assert!(
        text.contains("`xc pack 'o'\\''clock/missing.txt' --output missing.txt.tar.zst`"),
        "single quotes must escape so the suggestion pastes:\n{text}"
    );
    #[cfg(unix)]
    {
        let out = std::process::Command::new("sh")
            .args(["-c", "printf %s 'o'\\''clock/missing.txt'"])
            .output()
            .expect("sh");
        assert_eq!(String::from_utf8_lossy(&out.stdout), "o'clock/missing.txt");
    }
}

/// Quoting cannot save a leading dash — the shell strips quotes before flag
/// parsing — so the suggestion spells `./-x`, which names the same file.
#[test]
fn leading_dash_suggests_dot_slash() {
    let dir = tempdir().unwrap();
    let (text, code) = stderr_of(xc().current_dir(dir.path()).args(["pack", "--", "-x"]));
    assert_ne!(code, 0, "{text}");
    assert!(
        text.contains("source path ./-x not found"),
        "the diagnostic names the same file the suggestion spells:\n{text}"
    );
    assert!(
        text.contains("`xc pack ./-x --output ./-x.tar.zst`"),
        "no quoting, just the `./` prefix that parses as a positional:\n{text}"
    );
}

/// `cat`'s usage error and the truncated-archive `next:` line quote a spaced
/// archive the same way the receipt does.
#[test]
fn cat_and_damage_suggestions_quote_spaces() {
    let dir = tempdir().unwrap();
    fs::write(dir.path().join("a.txt"), b"hi\n").unwrap();
    let (_, code) =
        stderr_of(
            xc().current_dir(dir.path())
                .args(["pack", "a.txt", "--output", "q q.tar.zst"]),
        );
    assert_eq!(code, 0);

    let (text, code) =
        stderr_of(
            xc().current_dir(dir.path())
                .args(["cat", "q q.tar.zst", "a", "b"]),
        );
    assert_ne!(code, 0, "{text}");
    assert!(
        text.contains("`xc unpack 'q q.tar.zst' --only PATH...`"),
        "cat's pointer must quote the spaced archive:\n{text}"
    );

    let bytes = fs::read(dir.path().join("q q.tar.zst")).unwrap();
    fs::write(
        dir.path().join("cut q.tar.zst"),
        &bytes[..bytes.len() * 2 / 3],
    )
    .unwrap();
    let (text, code) = stderr_of(
        xc().current_dir(dir.path())
            .args(["unpack", "cut q.tar.zst"]),
    );
    assert_ne!(code, 0, "{text}");
    assert!(
        text.contains("`xc check 'cut q.tar.zst'`"),
        "the damage report's next step must quote too:\n{text}"
    );
}

/// A non-UTF-8 byte renders escaped — never raw — and the suggestion admits
/// it cannot be pasted instead of printing a command that names the wrong
/// file.
#[test]
#[cfg(unix)]
fn non_utf8_suggestion_is_escaped_and_says_so() {
    use std::os::unix::ffi::OsStringExt;
    let dir = tempdir().unwrap();
    let raw = std::ffi::OsString::from_vec(b"bad\xffmissing".to_vec());
    let missing = Path::new(&raw);

    let output = xc()
        .current_dir(dir.path())
        .arg("pack")
        .arg(missing)
        .output()
        .expect("run xc");
    assert!(!output.status.success());
    let text = String::from_utf8_lossy(&output.stderr).to_string();
    assert!(
        text.contains("'bad\\xFFmissing'"),
        "the byte renders escaped inside quotes:\n{text}"
    );
    assert!(
        text.contains("cannot be pasted"),
        "the suggestion says so rather than lying:\n{text}"
    );
    assert!(
        !output.stderr.windows(1).any(|w| w == b"\xff"),
        "no raw non-UTF-8 byte reaches the terminal"
    );
}
