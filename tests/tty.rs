//! U7: terminal output pinned under a real terminal.
//!
//! U1–U6 changed what `xc` draws; unpinned, the spinner's silence taught us,
//! that output rots. These tests run `xc` under a real pty (via `forkpty`, so
//! no new dev-dependency and no `script(1)` portability question), with
//! controlled `TERM`, width, and `NO_COLOR`, and capture raw bytes.
//!
//! Time-varying fields (elapsed clocks, ETAs, receipt durations) are masked
//! before comparison so the tests assert *structure*, not the clock.
//! Unix-only: a pty is a Unix concept, and `forkpty` lives in libc.

#![cfg(unix)]

use std::ffi::{CString, OsString};
use std::fs;
use std::io::Read;
use std::os::fd::FromRawFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tempfile::tempdir;

fn bin() -> PathBuf {
    assert_cmd::cargo::cargo_bin("xc")
}

struct PtyRun {
    code: i32,
    raw: Vec<u8>,
}

struct PtyOpts<'a> {
    args: Vec<OsString>,
    cwd: &'a Path,
    /// `None` means TERM is unset — the case the starting point hit.
    term: Option<&'a str>,
    width: u16,
    no_color: bool,
}

/// Run `xc` with both stdout and stderr on a pty slave of the given width.
/// Returns the exit code and the raw bytes the terminal saw.
fn run_pty(opts: &PtyOpts) -> PtyRun {
    // SAFETY: `forkpty` forks; the child only calls async-signal-safe
    // operations (setenv/unsetenv/chdir/exec) before exec'ing, the same
    // contract `portable-pty` relies on.
    unsafe {
        let mut master: libc::c_int = -1;
        let mut ws: libc::winsize = std::mem::zeroed();
        ws.ws_col = opts.width;
        ws.ws_row = 24;
        let pid = libc::forkpty(
            &mut master,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut ws,
        );
        assert!(pid >= 0, "forkpty failed");
        if pid == 0 {
            // Child: become xc.
            if let Some(term) = opts.term {
                let k = CString::new("TERM").unwrap();
                let v = CString::new(term).unwrap();
                libc::setenv(k.as_ptr(), v.as_ptr(), 1);
            } else {
                let k = CString::new("TERM").unwrap();
                libc::unsetenv(k.as_ptr());
            }
            let k = CString::new("NO_COLOR").unwrap();
            if opts.no_color {
                let v = CString::new("1").unwrap();
                libc::setenv(k.as_ptr(), v.as_ptr(), 1);
            } else {
                libc::unsetenv(k.as_ptr());
            }
            let cwd = CString::new(opts.cwd.as_os_str().as_bytes()).unwrap();
            assert_eq!(libc::chdir(cwd.as_ptr()), 0, "chdir failed");
            let prog = CString::new(bin().as_os_str().as_bytes()).unwrap();
            let cstrs: Vec<CString> = std::iter::once(prog.clone())
                .chain(
                    opts.args
                        .iter()
                        .map(|a| CString::new(a.as_bytes()).expect("NUL in arg")),
                )
                .collect();
            let mut ptrs: Vec<*const libc::c_char> = cstrs.iter().map(|c| c.as_ptr()).collect();
            ptrs.push(std::ptr::null());
            libc::execv(prog.as_ptr(), ptrs.as_ptr());
            libc::_exit(127);
        }
        // Parent: drain the master, then reap.
        let mut out = Vec::new();
        {
            let mut f = std::fs::File::from_raw_fd(master);
            let mut buf = [0u8; 8192];
            let deadline = Instant::now() + Duration::from_secs(60);
            loop {
                if Instant::now() > deadline {
                    libc::kill(pid, libc::SIGKILL);
                    panic!("pty run timed out: {:?}", opts.args);
                }
                // Poll rather than block forever: a child that outlives its
                // output (or a wedged commit) still hits the deadline above
                // via short reads.
                let mut fds = libc::pollfd {
                    fd: master,
                    events: libc::POLLIN,
                    revents: 0,
                };
                let ready = libc::poll(&mut fds, 1, 200);
                if ready <= 0 {
                    // Timeout: check whether the child is already gone.
                    let mut status = 0;
                    let w = libc::waitpid(pid, &mut status, libc::WNOHANG);
                    if w == pid {
                        break;
                    }
                    continue;
                }
                match f.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => out.extend_from_slice(&buf[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    // EIO is the pty's EOF: the slave went away.
                    Err(_) => break,
                }
                let mut status = 0;
                if libc::waitpid(pid, &mut status, libc::WNOHANG) == pid {
                    // Child gone; drain whatever is left, then stop. The
                    // slave is closed, so reads end with EIO promptly.
                    let flags = libc::fcntl(master, libc::F_GETFL);
                    libc::fcntl(master, libc::F_SETFL, flags | libc::O_NONBLOCK);
                    loop {
                        match f.read(&mut buf) {
                            Ok(0) => break,
                            Ok(n) => out.extend_from_slice(&buf[..n]),
                            Err(_) => break,
                        }
                    }
                    let code = if libc::WIFEXITED(status) {
                        libc::WEXITSTATUS(status)
                    } else {
                        128 + libc::WTERMSIG(status)
                    };
                    return PtyRun { code, raw: out };
                }
            }
            let mut status = 0;
            libc::waitpid(pid, &mut status, 0);
            let code = if libc::WIFEXITED(status) {
                libc::WEXITSTATUS(status)
            } else {
                128 + libc::WTERMSIG(status)
            };
            PtyRun { code, raw: out }
        }
    }
}

/// Strip ANSI CSI sequences and fold redraws into lines, so frames read as
/// text. Receipt, plan, and warning lines pass through untouched.
fn strip_cc(text: &str) -> String {
    // Pty cooks NL into CR NL; bar redraws use bare CR.
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut out = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for c in chars.by_ref() {
                    if c.is_ascii_alphabetic() || c == 'm' {
                        break;
                    }
                }
            }
            continue;
        }
        out.push(c);
    }
    out
}

/// Mask every time-varying field: the bar's `HH:MM:SS` clock, the vague ETA,
/// and receipt durations. Sizes, ratios, counts, and percents are the point
/// of the snapshot and stay.
fn normalize(raw: &[u8]) -> String {
    let text = strip_cc(&String::from_utf8_lossy(raw));
    let mut text = mask_elapsed_clock(&text);
    text = mask_eta(&text);
    text = mask_durations(&text);
    // Collapse blank lines the redraws leave behind.
    text.lines()
        .map(str::trim_end)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn mask_elapsed_clock(text: &str) -> String {
    // HH:MM:SS — exactly two digits per field from `elapsed_precise`.
    // Char-based: byte indexing would split multibyte UTF-8 (`→`, `…`).
    let c: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < c.len() {
        if i + 8 <= c.len()
            && c[i].is_ascii_digit()
            && c[i + 1].is_ascii_digit()
            && c[i + 2] == ':'
            && c[i + 3].is_ascii_digit()
            && c[i + 4].is_ascii_digit()
            && c[i + 5] == ':'
            && c[i + 6].is_ascii_digit()
            && c[i + 7].is_ascii_digit()
        {
            out.push_str("<ELAPSED>");
            i += 8;
        } else {
            out.push(c[i]);
            i += 1;
        }
    }
    out
}

fn mask_eta(text: &str) -> String {
    // "about 40 s left" / "about 5 min left" / "almost done".
    let mut out = text.to_string();
    loop {
        let Some(start) = out.find("about ") else {
            break;
        };
        let Some(end) = out[start..].find("left").map(|e| start + e + 4) else {
            break;
        };
        out.replace_range(start..end, "<ETA>");
    }
    out.replace("almost done", "<ETA>")
}

fn mask_durations(text: &str) -> String {
    // Receipt times: "50 ms", "1.3 s". Sizes ("36.0 KiB", "572 MiB") and
    // counts ("3,027 entries") never match: the unit must be bare `ms`
    // or `s` at a word boundary. Char-based to keep UTF-8 intact.
    let c: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < c.len() {
        if let Some(len) = match_ms(&c[i..]).or_else(|| match_s(&c[i..])) {
            out.push_str("<DUR>");
            i += len;
        } else {
            out.push(c[i]);
            i += 1;
        }
    }
    out
}

fn match_ms(rest: &[char]) -> Option<usize> {
    // <digits> ms
    let mut j = 0;
    while j < rest.len() && rest[j].is_ascii_digit() {
        j += 1;
    }
    if j == 0 || j + 3 > rest.len() {
        return None;
    }
    if rest[j] == ' ' && rest[j + 1] == 'm' && rest[j + 2] == 's' {
        Some(j + 3)
    } else {
        None
    }
}

fn match_s(rest: &[char]) -> Option<usize> {
    // <digits>[.<digits>] s  — but not the "36.0 KiB" kind: bare `s`.
    let mut j = 0;
    while j < rest.len() && rest[j].is_ascii_digit() {
        j += 1;
    }
    if j == 0 {
        return None;
    }
    if j < rest.len() && rest[j] == '.' {
        j += 1;
        let f = j;
        while j < rest.len() && rest[j].is_ascii_digit() {
            j += 1;
        }
        if j == f {
            return None;
        }
    }
    if j + 2 <= rest.len() && rest[j] == ' ' && rest[j + 1] == 's' {
        // Word boundary: "s" must not start another word ("36.0 KiB" has K).
        if j + 2 == rest.len() || !rest[j + 2].is_ascii_alphabetic() {
            return Some(j + 2);
        }
    }
    None
}

fn seed(dir: &Path) {
    let folder = dir.join("folder");
    fs::create_dir(&folder).unwrap();
    let mut text = String::with_capacity(200_000);
    let mut state: u64 = 0x243F_6A88_85A3_08D3;
    while text.len() < 200_000 {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        text.push_str(["alpha", "beta", "gamma", "delta"][(state >> 33) as usize % 4]);
        text.push(' ');
    }
    fs::write(folder.join("a.txt"), &text).unwrap();
    fs::write(folder.join("b.txt"), &text).unwrap();
}

/// Incompressible, so xz -9 takes seconds — the only honest way to make
/// `plain` (2 s gate) and SIGINT tests deterministic.
fn slow_source(dir: &Path, bytes: usize) {
    let mut out = Vec::with_capacity(bytes);
    let mut state: u64 = 0x2545_F491_4F6C_DD1D;
    while out.len() < bytes {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        out.extend_from_slice(&state.to_le_bytes());
    }
    fs::write(dir.join("big.bin"), &out).unwrap();
}

fn pack_pty(dir: &Path, width: u16) -> String {
    let run = run_pty(&PtyOpts {
        args: vec![
            OsString::from("--zstd"),
            OsString::from("--level"),
            OsString::from("1"),
            OsString::from("folder"),
            OsString::from("a.tar.zst"),
            OsString::from("--progress"),
            OsString::from("bar"),
        ],
        cwd: dir,
        term: Some("xterm-256color"),
        width,
        no_color: false,
    });
    assert_eq!(
        run.code,
        0,
        "pack failed: {:?}",
        strip_cc(&String::from_utf8_lossy(&run.raw))
    );
    normalize(&run.raw)
}

/// U7: the final bar frame and the receipt at 120 columns. The snapshot pins
/// what U1–U4 built: a percent-complete (never a bare ratio), the qualified
/// `(...% of input)` ratio, the persisted summary frame, and the receipt.
#[test]
fn pack_frame_and_receipt_at_120_columns() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let snap = pack_pty(dir.path(), 120);
    // A determinate bar: percent-complete is a bare percentage …
    assert!(snap.contains('%'), "no percentage at all:\n{snap}");
    // … while the ratio always carries its units (U3). The receipt shares
    // stderr and states its own ratio (`(6%, 17.70×)`), so only bar frames
    // are scanned here — and in a frame every `%` is either the bar's own
    // percent-complete or a qualified ratio.
    for line in snap.lines().filter(|l| {
        !(l.starts_with("xc: complete:")
            || l.starts_with("next:")
            || l.starts_with("xc: plan:")
            || l.starts_with("xc: warning:"))
    }) {
        for (idx, _) in line.match_indices('%') {
            let before = &line[..idx];
            let qualified = line[idx..].starts_with("% of input");
            let is_percent_complete = before
                .rsplit(|c: char| !c.is_ascii_digit())
                .next()
                .is_some_and(|digits| !digits.is_empty());
            assert!(
                qualified || is_percent_complete,
                "unqualified percentage in: {line}\n{snap}"
            );
        }
    }
    // The persisted summary frame states what was produced (U3).
    assert!(snap.contains('→'), "no summary frame:\n{snap}");
    // The plan line says where the archive goes before the bar starts.
    assert!(snap.contains("xc: plan: pack"), "no preflight:\n{snap}");
    // And the receipt closes the job (U4).
    assert!(snap.contains("complete: packed"), "no receipt:\n{snap}");
    assert!(snap.contains("entries"), "receipt has no count:\n{snap}");
    assert!(snap.contains("next: xc check"), "no next command:\n{snap}");
    // Times are masked, so the snapshot is clock-free.
    assert!(!snap.contains("about "), "unmasked ETA:\n{snap}");
}

/// U7: the same job at 50 columns. Percent and ETA are the last to go (U5);
/// the bar shrinks first, so a narrow terminal still sees how far along.
#[test]
fn pack_frame_and_receipt_at_50_columns() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let snap = pack_pty(dir.path(), 50);
    assert!(snap.contains('%'), "percent lost at 50 cols:\n{snap}");
    assert!(
        snap.contains("complete: packed"),
        "receipt lost at 50 cols:\n{snap}"
    );
    assert!(snap.contains("entries"), "count lost at 50 cols:\n{snap}");
}

/// U19: the pack preflight names the sources, the destination, the profile,
/// and — for a derived name — whose choice it was. A job-surface pack of
/// two sources in a directory named after the temp dir reads
/// `plan: pack folder second → <tmp>.tar.zst [tar, balanced] (named after
/// the current directory)`.
#[test]
fn pack_preflight_names_profile_and_derived_name() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let second = dir.path().join("second");
    fs::create_dir(&second).unwrap();
    fs::write(second.join("b.txt"), b"b\n").unwrap();
    let here = dir
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let run = run_pty(&PtyOpts {
        args: vec![
            OsString::from("pack"),
            OsString::from("folder"),
            OsString::from("second"),
            OsString::from("--dry-run"),
        ],
        cwd: dir.path(),
        term: Some("xterm-256color"),
        width: 120,
        no_color: false,
    });
    assert_eq!(
        run.code,
        0,
        "{:?}",
        strip_cc(&String::from_utf8_lossy(&run.raw))
    );
    let snap = normalize(&run.raw);
    let expected = format!("plan: pack folder second → {here}.tar.zst [tar, balanced]");
    assert!(snap.contains(&expected), "no U19 preflight:\n{snap}");
    assert!(
        snap.contains("(named after the current directory)"),
        "no derived-name clause:\n{snap}"
    );
}

/// U19: an explicit destination carries no clause — the name was the user's.
#[test]
fn pack_preflight_explicit_destination_has_no_clause() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let run = run_pty(&PtyOpts {
        args: vec![
            OsString::from("pack"),
            OsString::from("folder"),
            OsString::from("--output"),
            OsString::from("mine.tar.zst"),
            OsString::from("--dry-run"),
        ],
        cwd: dir.path(),
        term: Some("xterm-256color"),
        width: 120,
        no_color: false,
    });
    assert_eq!(
        run.code,
        0,
        "{:?}",
        strip_cc(&String::from_utf8_lossy(&run.raw))
    );
    let snap = normalize(&run.raw);
    assert!(
        snap.contains("plan: pack folder → mine.tar.zst [tar, balanced]"),
        "no preflight:\n{snap}"
    );
    assert!(
        !snap.contains("named after") && !snap.contains("derived name"),
        "explicit destination wrongly claimed as derived:\n{snap}"
    );
}

/// U7: unpack, check, and info all draw determinate frames under a terminal,
/// and each leaves its receipt. (U2's totals are free, so all three share
/// the compressed-bytes display.)
#[test]
fn unpack_check_info_frames_at_both_widths() {
    for width in [120u16, 50] {
        let dir = tempdir().unwrap();
        seed(dir.path());
        // Pack quietly off-terminal for the fixture.
        assert_cmd::Command::cargo_bin("xc")
            .unwrap()
            .current_dir(dir.path())
            .args(["--zstd", "--level", "1", "folder", "a.tar.zst", "-q"])
            .assert()
            .success();
        for args in [
            vec!["-x", "a.tar.zst", "out", "--progress", "bar"],
            vec!["check", "a.tar.zst", "--progress", "bar"],
            vec!["info", "a.tar.zst", "--progress", "bar"],
        ] {
            let owned: Vec<OsString> = args.iter().map(OsString::from).collect();
            let run = run_pty(&PtyOpts {
                args: owned,
                cwd: dir.path(),
                term: Some("xterm-256color"),
                width,
                no_color: false,
            });
            assert_eq!(
                run.code,
                0,
                "{args:?} failed at {width}: {:?}",
                strip_cc(&String::from_utf8_lossy(&run.raw))
            );
            let snap = normalize(&run.raw);
            assert!(
                snap.contains('%') || snap.contains("read"),
                "{args:?} drew nothing at {width}:\n{snap}"
            );
        }
        // Receipts close each job.
        let out = |a: &[&str]| {
            let owned: Vec<OsString> = a.iter().map(OsString::from).collect();
            normalize(
                &run_pty(&PtyOpts {
                    args: owned,
                    cwd: dir.path(),
                    term: Some("xterm-256color"),
                    width,
                    no_color: false,
                })
                .raw,
            )
        };
        // (Fresh dir per width, so re-run unpack/check for receipt text.)
        let _ = out(&["-x", "a.tar.zst", "out2", "--progress", "bar"]);
        let check = out(&["check", "a.tar.zst", "--progress", "bar"]);
        assert!(check.contains("no problems"), "check receipt:\n{check}");
    }
}

/// U7: `list` to a TTY shows no bar — the names *are* the progress (U2).
#[test]
fn list_to_a_tty_shows_names_not_a_bar() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    assert_cmd::Command::cargo_bin("xc")
        .unwrap()
        .current_dir(dir.path())
        .args(["--zstd", "folder", "a.tar.zst", "-q"])
        .assert()
        .success();
    let run = run_pty(&PtyOpts {
        args: vec![OsString::from("list"), OsString::from("a.tar.zst")],
        cwd: dir.path(),
        term: Some("xterm-256color"),
        width: 120,
        no_color: false,
    });
    assert_eq!(run.code, 0);
    let text = strip_cc(&String::from_utf8_lossy(&run.raw));
    assert!(text.contains("folder/a.txt"), "no listing:\n{text}");
    assert!(
        !text.contains('\r') && !text.contains("Compressing") && !text.contains("Restoring"),
        "list drew a bar:\n{text:?}"
    );
}

/// U7: `plain` on a redirected stderr is sentences, not redraws. Forced
/// `plain` (no 2 s gate question) over a real job.
#[test]
fn plain_output_is_sentences_not_redraws() {
    let dir = tempdir().unwrap();
    slow_source(dir.path(), 7_000_000);
    let out = std::process::Command::new(bin())
        .current_dir(dir.path())
        .args([
            "--xz",
            "--level",
            "9",
            "-T",
            "1",
            "big.bin",
            "out.tar.xz",
            "--progress",
            "plain",
        ])
        .output()
        .expect("spawn");
    assert!(out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(
        !stderr.contains('\r') && !stderr.contains('\u{1b}'),
        "plain redrew: {stderr:?}"
    );
    // A >2 s job narrates; a short one would stay silent (next test).
    assert!(
        stderr
            .lines()
            .any(|l| l.starts_with("xc: ") && l.contains('%')),
        "no plain progress line: {stderr:?}"
    );
    assert!(
        stderr.contains("complete: packed"),
        "no receipt: {stderr:?}"
    );
}

/// U7: non-TTY runs are byte-exact on stderr — `plain` cannot leak into
/// scripts that expect silence under 2 s. Fast jobs print the receipt and
/// nothing else.
#[test]
fn short_redirected_runs_print_only_the_receipt() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    // Pack first for the read cases; its own stderr must already be
    // receipt-only (the first assertion of the byte-exact contract).
    let pack_out = std::process::Command::new(bin())
        .current_dir(dir.path())
        .args(["--zstd", "--level", "1", "folder", "a.tar.zst"])
        .output()
        .expect("pack fixture");
    assert!(pack_out.status.success(), "pack fixture failed");
    let pack_err = String::from_utf8_lossy(&pack_out.stderr).to_string();
    assert!(
        !pack_err.contains('\r') && !pack_err.contains('\u{1b}'),
        "pack leaked display bytes: {pack_err:?}"
    );
    for args in [vec!["-x", "a.tar.zst", "out"], vec!["check", "a.tar.zst"]] {
        let out = std::process::Command::new(bin())
            .current_dir(dir.path())
            .args(&args)
            .env("TERM", "xterm-256color")
            .output()
            .expect("spawn");
        assert!(out.status.success(), "{args:?} failed");
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        assert!(
            !stderr.contains('\r') && !stderr.contains('\u{1b}'),
            "{args:?} leaked display bytes: {stderr:?}"
        );
        for line in stderr.lines().filter(|l| !l.trim().is_empty()) {
            assert!(
                line.starts_with("xc: complete:")
                    || line.starts_with("next:")
                    || line.starts_with("xc: warning:")
                    || line.starts_with("xc: completed with"),
                "{args:?} wrote a non-receipt line: {line:?} in {stderr:?}"
            );
        }
    }
}

/// U7: TERM unset (or `dumb`) selects `plain`, not silence — the exact defect
/// the starting point captured. A >2 s job narrates under no TERM; with a
/// terminal it draws a bar instead.
#[test]
fn term_unset_narrates_instead_of_going_silent() {
    let dir = tempdir().unwrap();
    slow_source(dir.path(), 7_000_000);
    let run = run_pty(&PtyOpts {
        args: vec![
            OsString::from("--xz"),
            OsString::from("--level"),
            OsString::from("9"),
            OsString::from("-T"),
            OsString::from("1"),
            OsString::from("big.bin"),
            OsString::from("out.tar.xz"),
        ],
        cwd: dir.path(),
        term: None,
        width: 120,
        no_color: false,
    });
    assert_eq!(run.code, 0);
    let text = strip_cc(&String::from_utf8_lossy(&run.raw));
    assert!(
        text.lines()
            .any(|l| l.starts_with("xc: ") && l.contains('%')),
        "TERM unset went silent (the starting-point bug):\n{text:?}"
    );
    assert!(
        !text.contains("Compressing") || text.contains("xc: "),
        "TERM unset drew a bar that cannot render:\n{text:?}"
    );
}

/// U7: NO_COLOR is honored — no SGR color sequences, but the bar itself
/// remains. Asserts on sequence *shape* (CSI … `m`) so cursor motions
/// (`\x1b[2K`, `\x1b[1A`) don't count as color.
#[test]
fn no_color_draws_without_sgr() {
    fn sgr_sequences(raw: &[u8]) -> Vec<String> {
        let text = String::from_utf8_lossy(raw);
        let mut out = Vec::new();
        let mut chars = text.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\u{1b}' && chars.peek() == Some(&'[') {
                chars.next();
                let mut seq = String::new();
                for c in chars.by_ref() {
                    seq.push(c);
                    if c.is_ascii_alphabetic() {
                        break;
                    }
                }
                if seq.ends_with('m') {
                    out.push(seq);
                }
            }
        }
        out
    }

    for no_color in [false, true] {
        let dir = tempdir().unwrap();
        seed(dir.path());
        let run = run_pty(&PtyOpts {
            args: vec![
                OsString::from("--zstd"),
                OsString::from("--level"),
                OsString::from("1"),
                OsString::from("folder"),
                OsString::from("a.tar.zst"),
                OsString::from("--progress"),
                OsString::from("bar"),
            ],
            cwd: dir.path(),
            term: Some("xterm-256color"),
            width: 120,
            no_color,
        });
        assert_eq!(run.code, 0);
        let sgr = sgr_sequences(&run.raw);
        if no_color {
            assert!(sgr.is_empty(), "color under NO_COLOR: {sgr:?}");
        } else {
            assert!(!sgr.is_empty(), "no color without NO_COLOR?");
        }
        // Either way the bar and receipt survive.
        let snap = normalize(&run.raw);
        assert!(snap.contains("complete: packed"), "receipt lost:\n{snap}");
    }
}

/// U7: a warning printed mid-job shares the terminal with the bar without
/// tearing it — each on its own line.
#[test]
fn warning_shares_the_terminal_with_the_bar() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    let run = run_pty(&PtyOpts {
        args: vec![
            OsString::from("--gzip"),
            OsString::from("--level"),
            OsString::from("99"),
            OsString::from("folder"),
            OsString::from("a.tar.gz"),
            OsString::from("--progress"),
            OsString::from("bar"),
        ],
        cwd: dir.path(),
        term: Some("xterm-256color"),
        width: 120,
        no_color: false,
    });
    assert_eq!(run.code, 0);
    let snap = normalize(&run.raw);
    assert!(
        snap.contains("xc: warning: level 99 clamped to 9"),
        "warning lost:\n{snap}"
    );
    assert!(
        snap.contains("complete: packed"),
        "receipt lost beside warning:\n{snap}"
    );
    // The warning owns its line; it is not spliced into a bar frame.
    assert!(
        snap.lines().any(|l| l.starts_with("xc: warning:")),
        "warning shares a line with a frame:\n{snap}"
    );
}

/// U7: a member name containing escape bytes cannot escape its line. The
/// bar message carries the sanitized form; the raw control bytes never
/// reach the terminal from the filename.
///
/// A single evil member plus `-v`: the verbose line persists in scrollback
/// with the *full* sanitized name (the bar message itself keeps only a
/// 14-character tail), so this pins the whole sanitizer, not just the tail.
#[test]
fn escape_bytes_in_member_names_stay_on_their_line() {
    let dir = tempdir().unwrap();
    let folder = dir.path().join("folder");
    fs::create_dir(&folder).unwrap();
    // ESC + CSI-looking bytes and a newline inside the name.
    let evil = "bad\x1b[31m\nname.txt";
    fs::write(folder.join(evil), "evil").unwrap();
    let run = run_pty(&PtyOpts {
        args: vec![
            OsString::from("--zstd"),
            OsString::from("folder"),
            OsString::from("a.tar.zst"),
            OsString::from("--progress"),
            OsString::from("bar"),
            OsString::from("-v"),
        ],
        cwd: dir.path(),
        term: Some("xterm-256color"),
        width: 120,
        no_color: false,
    });
    assert_eq!(run.code, 0);
    // The filename's own ESC [ 3 1 m sequence must not appear: the renderer
    // only ever emits its own green/dim/motion sequences.
    let raw = String::from_utf8_lossy(&run.raw).to_string();
    assert!(
        !raw.contains("bad\x1b[31m"),
        "raw escape bytes reached the terminal"
    );
    let snap = normalize(&run.raw);
    assert!(
        snap.contains("bad�[31m␊name.txt"),
        "sanitized name missing:\n{snap}"
    );
}

/// U7: SIGINT under a real terminal lands below the bar it interrupted —
/// the renderer path with a true terminal target (the piped `bar` tests
/// cover the forced target). Write phase; scan/commit are pinned in
/// `tests/interrupt.rs`.
#[test]
fn sigint_under_a_pty_lands_below_the_bar() {
    let dir = tempdir().unwrap();
    slow_source(dir.path(), 3_000_000);
    // SAFETY: same forkpty contract as the harness; the parent keeps the
    // master and the child's pid for the signal.
    unsafe {
        let mut master: libc::c_int = -1;
        let mut ws: libc::winsize = std::mem::zeroed();
        ws.ws_col = 120;
        ws.ws_row = 24;
        let pid = libc::forkpty(
            &mut master,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut ws,
        );
        assert!(pid >= 0);
        if pid == 0 {
            let k = CString::new("TERM").unwrap();
            let v = CString::new("xterm-256color").unwrap();
            libc::setenv(k.as_ptr(), v.as_ptr(), 1);
            let cwd = CString::new(dir.path().as_os_str().as_bytes()).unwrap();
            libc::chdir(cwd.as_ptr());
            let prog = CString::new(bin().as_os_str().as_bytes()).unwrap();
            let a: Vec<CString> = [
                "--xz",
                "--level",
                "9",
                "-T",
                "1",
                "big.bin",
                "out.tar.xz",
                "--progress",
                "bar",
            ]
            .iter()
            .map(|s| CString::new(*s).unwrap())
            .collect();
            let mut ptrs: Vec<*const libc::c_char> = std::iter::once(prog.as_ptr())
                .chain(a.iter().map(|c| c.as_ptr()))
                .collect();
            ptrs.push(std::ptr::null());
            // argv[0] as xc.
            libc::execv(prog.as_ptr(), ptrs.as_ptr());
            libc::_exit(127);
        }
        // Wait for the partial archive, then interrupt the write.
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let started = fs::read_dir(dir.path())
                .map(|rd| {
                    rd.flatten()
                        .any(|e| e.file_name().to_string_lossy().starts_with("out.tar.xz"))
                })
                .unwrap_or(false);
            if started {
                break;
            }
            assert!(Instant::now() < deadline, "pack never started");
            std::hint::spin_loop();
        }
        assert_eq!(libc::kill(pid, libc::SIGINT), 0);
        // Drain and reap.
        let mut raw = Vec::new();
        {
            let mut f = std::fs::File::from_raw_fd(master);
            let mut buf = [0u8; 8192];
            loop {
                match f.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => raw.extend_from_slice(&buf[..n]),
                    Err(_) => break,
                }
            }
            // `f` closes master here.
        }
        let mut status = 0;
        libc::waitpid(pid, &mut status, 0);
        let code = if libc::WIFEXITED(status) {
            libc::WEXITSTATUS(status)
        } else {
            128 + libc::WTERMSIG(status)
        };
        assert_eq!(
            code,
            130,
            "output: {:?}",
            strip_cc(&String::from_utf8_lossy(&raw))
        );
        let snap = normalize(&raw);
        let last = snap.lines().last().unwrap_or_default().to_string();
        assert!(
            last.starts_with("xc: interrupted after"),
            "message not below the bar:\n{snap}"
        );
        assert!(!snap.contains("100%"), "bar claims completion:\n{snap}");
    }
}
