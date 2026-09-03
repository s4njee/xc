//! U13: a listing a person can read, pinned under real terminals.
//!
//! Human long listings, trees, the TTY summary line, the `--format tsv`
//! rename (with `--format long` as a warned alias), and the `(junk)`
//! markers — at 120 and 50 columns, including a member name with control
//! bytes. Times are masked before comparison; structure is asserted, not
//! the clock. Unix-only, like the U7 pty suite.

#![cfg(unix)]

use std::ffi::{CString, OsString};
use std::fs;
use std::io::Read;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tempfile::tempdir;

fn bin() -> PathBuf {
    assert_cmd::cargo::cargo_bin("xc")
}

fn run_pty(args: &[&str], cwd: &Path, width: u16) -> (i32, Vec<u8>) {
    // SAFETY: `forkpty` forks; the child only calls async-signal-safe
    // operations before exec'ing, the same contract the U7 suite relies on.
    unsafe {
        let mut master: libc::c_int = -1;
        let mut ws: libc::winsize = std::mem::zeroed();
        ws.ws_col = width;
        ws.ws_row = 24;
        let pid = libc::forkpty(
            &mut master,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut ws,
        );
        assert!(pid >= 0, "forkpty failed");
        if pid == 0 {
            let k = CString::new("TERM").unwrap();
            let v = CString::new("xterm-256color").unwrap();
            libc::setenv(k.as_ptr(), v.as_ptr(), 1);
            let cwd = CString::new(cwd.as_os_str().as_bytes()).unwrap();
            assert_eq!(libc::chdir(cwd.as_ptr()), 0, "chdir failed");
            let prog = CString::new(bin().as_os_str().as_bytes()).unwrap();
            let cstrs: Vec<CString> = std::iter::once(prog.clone())
                .chain(args.iter().map(|a| CString::new(*a).unwrap()))
                .collect();
            let mut ptrs: Vec<*const libc::c_char> = cstrs.iter().map(|c| c.as_ptr()).collect();
            ptrs.push(std::ptr::null());
            libc::execv(prog.as_ptr(), ptrs.as_ptr());
            libc::_exit(127);
        }
        use std::os::fd::FromRawFd;
        let mut f = std::fs::File::from_raw_fd(master);
        let mut out = Vec::new();
        let mut buf = [0u8; 8192];
        let deadline = Instant::now() + Duration::from_secs(60);
        let code = loop {
            if Instant::now() > deadline {
                libc::kill(pid, libc::SIGKILL);
                panic!("pty run timed out: {args:?}");
            }
            let mut fds = libc::pollfd {
                fd: master,
                events: libc::POLLIN,
                revents: 0,
            };
            if libc::poll(&mut fds, 1, 200) <= 0 {
                let mut status = 0;
                if libc::waitpid(pid, &mut status, libc::WNOHANG) == pid {
                    break exit_code(status);
                }
                continue;
            }
            match f.read(&mut buf) {
                Ok(0) => {}
                Ok(n) => out.extend_from_slice(&buf[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    let mut status = 0;
                    libc::waitpid(pid, &mut status, 0);
                    break exit_code(status);
                }
            }
            let mut status = 0;
            if libc::waitpid(pid, &mut status, libc::WNOHANG) == pid {
                let flags = libc::fcntl(master, libc::F_GETFL);
                libc::fcntl(master, libc::F_SETFL, flags | libc::O_NONBLOCK);
                loop {
                    match f.read(&mut buf) {
                        Ok(0) => break,
                        Ok(n) => out.extend_from_slice(&buf[..n]),
                        Err(_) => break,
                    }
                }
                break exit_code(status);
            }
        };
        (code, out)
    }
}

fn exit_code(status: libc::c_int) -> i32 {
    if libc::WIFEXITED(status) {
        libc::WEXITSTATUS(status)
    } else {
        128 + libc::WTERMSIG(status)
    }
}

/// Strip CSI sequences, fold redraws, and mask the local date.
/// Times vary by machine and timezone; the snapshot pins shape.
fn normalize(raw: &[u8]) -> String {
    let text = String::from_utf8_lossy(raw)
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let mut bare = String::new();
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
        bare.push(c);
    }
    mask_date(&bare)
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn mask_date(text: &str) -> String {
    // YYYY-MM-DD HH:MM — exactly the human-long clock shape.
    let c: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let digit = |c: &[char], i: usize| i < c.len() && c[i].is_ascii_digit();
    while i < c.len() {
        let is_date = i + 16 <= c.len()
            && digit(&c, i)
            && digit(&c, i + 1)
            && digit(&c, i + 2)
            && digit(&c, i + 3)
            && c[i + 4] == '-'
            && digit(&c, i + 5)
            && digit(&c, i + 6)
            && c[i + 7] == '-'
            && digit(&c, i + 8)
            && digit(&c, i + 9)
            && c[i + 10] == ' '
            && digit(&c, i + 11)
            && digit(&c, i + 12)
            && c[i + 13] == ':'
            && digit(&c, i + 14)
            && digit(&c, i + 15);
        if is_date {
            out.push_str("<DATE>");
            i += 16;
        } else {
            out.push(c[i]);
            i += 1;
        }
    }
    out
}

fn fixture(dir: &Path) -> PathBuf {
    let photos = dir.join("photos");
    fs::create_dir(&photos).unwrap();
    fs::write(photos.join("img1.txt"), "0123456789abcdef").unwrap();
    fs::create_dir(photos.join("sub")).unwrap();
    fs::write(photos.join("sub/b.txt"), "x\n").unwrap();
    symlink("img1.txt", photos.join("link.txt")).unwrap();
    fs::write(photos.join(".DS_Store"), "junk\n").unwrap();
    // A name with control bytes: newline and ESC.
    let evil = OsString::from_vec(b"bad\x1b\nname.txt".to_vec());
    fs::write(photos.join(&evil), "evil\n").unwrap();
    let archive = dir.join("photos.tar.zst");
    assert_cmd::Command::cargo_bin("xc")
        .unwrap()
        .current_dir(dir)
        // Keep the junk in the archive: the listing tests need members
        // the default pack would leave out (U12).
        .args([
            "pack",
            "photos",
            "--output",
            "photos.tar.zst",
            "--include-junk",
            "-q",
        ])
        .assert()
        .success();
    archive
}

/// `--long` reads like ls: modes, right-aligned sizes, dates, targets.
#[test]
fn human_long_has_modes_sizes_dates_targets() {
    for width in [120u16, 50] {
        let dir = tempdir().unwrap();
        fixture(dir.path());
        let (code, raw) = run_pty(&["list", "photos.tar.zst", "--long"], dir.path(), width);
        assert_eq!(code, 0);
        let snap = normalize(&raw);
        // Modes lead every line; symlink shows its target after →.
        assert!(snap.contains("-rw-r--r--"), "no modes at {width}:\n{snap}");
        assert!(snap.contains("d"), "no directory row at {width}:\n{snap}");
        assert!(
            snap.contains("link.txt → img1.txt"),
            "no target at {width}:\n{snap}"
        );
        assert!(snap.contains("<DATE>"), "no date at {width}:\n{snap}");
        assert!(
            snap.contains("photos/img1.txt"),
            "no names at {width}:\n{snap}"
        );
        // Sizes share one right-aligned column.
        let starts: Vec<usize> = snap
            .lines()
            .filter(|l| l.contains("img1.txt") || l.contains("b.txt") || l.contains("link.txt"))
            .filter_map(|l| l.find("photos/"))
            .collect();
        assert!(
            starts.len() >= 3 && starts.windows(2).all(|w| w[0] == w[1]),
            "size column not aligned at {width}:\n{snap}"
        );
        // Junk is marked; the TTY summary closes the listing.
        assert!(
            snap.contains(".DS_Store (junk)"),
            "no junk mark at {width}:\n{snap}"
        );
        assert!(snap.contains("members,"), "no summary at {width}:\n{snap}");
        assert!(
            snap.contains("in the archive"),
            "no archive size at {width}:\n{snap}"
        );
    }
}

/// `-l` is `--long`.
#[test]
fn short_l_is_long() {
    let dir = tempdir().unwrap();
    fixture(dir.path());
    let out = std::process::Command::new(bin())
        .current_dir(dir.path())
        .args(["list", "photos.tar.zst", "-l"])
        .output()
        .expect("spawn");
    assert!(out.status.success());
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(text.contains("-rw-r--r--"), "{text}");
}

/// The tree rolls totals up, truncates by depth, and marks junk.
#[test]
fn tree_totals_depth_and_junk() {
    for width in [120u16, 50] {
        let dir = tempdir().unwrap();
        fixture(dir.path());
        let (code, raw) = run_pty(&["list", "photos.tar.zst", "--tree"], dir.path(), width);
        assert_eq!(code, 0);
        let snap = normalize(&raw);
        assert!(
            snap.contains("photos/ ("),
            "no dir totals at {width}:\n{snap}"
        );
        assert!(
            snap.contains("entries,"),
            "no entry totals at {width}:\n{snap}"
        );
        assert!(snap.contains("  sub/ ("), "no nesting at {width}:\n{snap}");
        assert!(
            snap.contains(".DS_Store (junk)"),
            "no junk mark at {width}:\n{snap}"
        );
        assert!(snap.contains("members,"), "no summary at {width}:\n{snap}");

        let (code, raw) = run_pty(
            &["list", "photos.tar.zst", "--tree", "--depth", "1"],
            dir.path(),
            width,
        );
        assert_eq!(code, 0);
        let top = normalize(&raw);
        assert!(top.contains("photos/ ("), "no top level at {width}:\n{top}");
        assert!(
            !top.contains("img1.txt") && !top.contains("b.txt"),
            "depth 1 leaked children at {width}:\n{top}"
        );
    }
}

/// Control bytes cannot escape their line in human formats, and the TSV
/// form stays byte-identical (raw).
#[test]
fn control_bytes_escaped_in_human_raw_in_tsv() {
    let dir = tempdir().unwrap();
    fixture(dir.path());

    let out = std::process::Command::new(bin())
        .current_dir(dir.path())
        .args(["list", "photos.tar.zst", "--long"])
        .output()
        .expect("spawn");
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(!text.contains("bad\x1b\nname"), "raw escape in --long");
    assert!(text.contains('�') && text.contains('␊'), "{text}");

    let out = std::process::Command::new(bin())
        .current_dir(dir.path())
        .args(["list", "photos.tar.zst", "--tree"])
        .output()
        .expect("spawn");
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(!text.contains("bad\x1b\nname"), "raw escape in --tree");

    // TSV keeps the raw bytes: the machine contract is unchanged.
    let out = std::process::Command::new(bin())
        .current_dir(dir.path())
        .args(["list", "photos.tar.zst", "--format", "tsv"])
        .output()
        .expect("spawn");
    assert!(
        out.stdout.windows(9).any(|w| w == b"bad\x1b\nname"),
        "tsv altered"
    );
}

/// `--format long` warns and behaves like `tsv`, byte for byte.
#[test]
fn format_long_is_a_warned_tsv_alias() {
    let dir = tempdir().unwrap();
    fixture(dir.path());

    let tsv = std::process::Command::new(bin())
        .current_dir(dir.path())
        .args(["list", "photos.tar.zst", "--format", "tsv"])
        .output()
        .expect("spawn");
    let long = std::process::Command::new(bin())
        .current_dir(dir.path())
        .args(["list", "photos.tar.zst", "--format", "long"])
        .output()
        .expect("spawn");
    assert!(long.status.success());
    assert_eq!(tsv.stdout, long.stdout, "alias diverged from tsv");
    let stderr = String::from_utf8_lossy(&long.stderr).to_string();
    assert!(stderr.contains("deprecated"), "{stderr}");
    assert!(stderr.contains("--format tsv"), "{stderr}");
}

/// Every format renders under a terminal at both widths: names, tsv,
/// human, tree, and json. Widths pin behavior, not adaptation — the
/// layouts are fixed-width by design.
#[test]
fn all_formats_render_at_both_widths() {
    for width in [120u16, 50] {
        let dir = tempdir().unwrap();
        fixture(dir.path());
        for args in [
            vec!["list", "photos.tar.zst"],
            vec!["list", "photos.tar.zst", "--format", "tsv"],
            vec!["list", "photos.tar.zst", "--long"],
            vec!["list", "photos.tar.zst", "--tree"],
            vec!["list", "photos.tar.zst", "--format", "json"],
        ] {
            let (code, raw) = run_pty(&args, dir.path(), width);
            assert_eq!(code, 0, "{args:?} at {width}");
            let snap = normalize(&raw);
            assert!(
                snap.contains("img1.txt"),
                "{args:?} empty at {width}:\n{snap}"
            );
            assert!(snap.contains("members,"), "{args:?} no summary at {width}");
        }
        // JSON stays machine-readable under a terminal too.
        let (code, raw) = run_pty(
            &["list", "photos.tar.zst", "--format", "json"],
            dir.path(),
            width,
        );
        assert_eq!(code, 0);
        let text = String::from_utf8_lossy(&raw).to_string();
        let start = text.find('{').expect("JSON in output");
        // Strip the trailing TTY summary before parsing: it is stderr
        // chatter on the same terminal, not part of the document.
        let end = text.rfind('}').expect("JSON end");
        let doc: serde_json::Value = serde_json::from_str(&text[start..=end]).unwrap();
        assert_eq!(doc["schema_version"], "xc.list.v1");
    }
}

/// Off a terminal there is no summary line: `xc list | wc -l` is unchanged.
#[test]
fn piped_list_has_no_summary() {
    let dir = tempdir().unwrap();
    fixture(dir.path());
    for args in [
        vec!["list", "photos.tar.zst"],
        vec!["list", "photos.tar.zst", "--long"],
        vec!["list", "photos.tar.zst", "--tree"],
        vec!["list", "photos.tar.zst", "--format", "tsv"],
        vec!["list", "photos.tar.zst", "--format", "json"],
    ] {
        let out = std::process::Command::new(bin())
            .current_dir(dir.path())
            .args(&args)
            .output()
            .expect("spawn");
        assert!(out.status.success(), "{args:?}");
        let stderr = String::from_utf8_lossy(&out.stderr).to_string();
        assert!(
            !stderr.contains("members,"),
            "{args:?} leaked a summary off-terminal: {stderr:?}"
        );
    }
}
