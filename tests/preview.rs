//! U14: preview before you restore.
//!
//! `unpack --dry-run` on a terminal prints the plan line, the top-level
//! entries, the junk summary, and the conflicts; the real `unpack` shows
//! the same block only for multi-top archives or conflicts; `--dry-run
//! --json` carries the top level. Unix-only: the block is a TTY preflight.

#![cfg(unix)]

use std::ffi::CString;
use std::fs;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tempfile::tempdir;

fn bin() -> PathBuf {
    assert_cmd::cargo::cargo_bin("xc")
}

fn run_pty(args: &[&str], cwd: &Path) -> (i32, String) {
    // SAFETY: `forkpty` forks; the child only calls async-signal-safe
    // operations before exec'ing, the same contract the U7 suite relies on.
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
        // Strip redraws; keep structure.
        let text = String::from_utf8_lossy(&out)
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
        (code, bare)
    }
}

fn exit_code(status: libc::c_int) -> i32 {
    if libc::WIFEXITED(status) {
        libc::WEXITSTATUS(status)
    } else {
        128 + libc::WTERMSIG(status)
    }
}

fn seed(dir: &Path) {
    let photos = dir.join("photos");
    fs::create_dir(&photos).unwrap();
    for i in 0..12 {
        fs::write(photos.join(format!("f{i}.txt")), format!("new {i}\n")).unwrap();
    }
    fs::write(photos.join(".DS_Store"), "junk\n").unwrap();
    let other = dir.join("other");
    fs::create_dir(&other).unwrap();
    fs::write(other.join("c.txt"), "c\n").unwrap();
    assert_cmd::Command::cargo_bin("xc")
        .unwrap()
        .current_dir(dir)
        .args([
            "pack",
            "photos",
            "other",
            "--output",
            "multi.tar.zst",
            "--include-junk",
            "-q",
        ])
        .assert()
        .success();
    fs::rename(dir.join("photos"), dir.join("photos-src")).unwrap();
}

/// The dry run shows the whole block on a terminal: plan, tops, junk,
/// and conflicts — and writes nothing.
#[test]
fn dry_run_shows_block_on_tty() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    // Twelve pre-existing files: conflicts, capped at ten plus a count.
    let here = dir.path().join("h");
    fs::create_dir(&here).unwrap();
    fs::copy(dir.path().join("multi.tar.zst"), here.join("multi.tar.zst")).unwrap();
    for i in 0..12 {
        fs::create_dir_all(here.join("photos")).unwrap();
        fs::write(here.join(format!("photos/f{i}.txt")), format!("old {i}\n")).unwrap();
    }

    let (code, output) = run_pty(&["unpack", "multi.tar.zst", "--here", "--dry-run"], &here);
    assert_eq!(code, 0, "{output}");
    assert!(output.contains("plan: unpack multi.tar.zst"), "{output}");
    assert!(output.contains("xc: top-level entries:"), "{output}");
    assert!(output.contains("photos/ ("), "{output}");
    assert!(output.contains("other/ ("), "{output}");
    assert!(output.contains("xc: junk:"), "{output}");
    assert!(output.contains(".DS_Store"), "{output}");
    assert!(
        output.contains("xc: conflicts (keep-existing):"),
        "{output}"
    );
    assert!(output.contains("--overwrite"), "{output}");
    assert!(output.contains("… and 2 more"), "{output}");
    // Nothing landed.
    assert_eq!(fs::read(here.join("photos/f0.txt")).unwrap(), b"old 0\n");
    assert!(!here.join("other").exists());
}

/// Piped dry runs stay the stable plan: no block.
#[test]
fn dry_run_piped_has_no_block() {
    let dir = tempdir().unwrap();
    seed(dir.path());

    let out = std::process::Command::new(bin())
        .current_dir(dir.path())
        .args(["unpack", "multi.tar.zst", "--dry-run"])
        .output()
        .expect("spawn");
    assert!(out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(stderr.contains("plan: unpack"), "{stderr}");
    assert!(!stderr.contains("top-level entries"), "{stderr}");
    assert!(!stderr.contains("xc: junk:"), "{stderr}");
    assert!(!stderr.contains("xc: conflicts"), "{stderr}");
}

/// The JSON plan carries the top level, piped or not.
#[test]
fn dry_run_json_has_top_level() {
    let dir = tempdir().unwrap();
    seed(dir.path());

    let out = std::process::Command::new(bin())
        .current_dir(dir.path())
        .args(["unpack", "multi.tar.zst", "--dry-run", "--json"])
        .output()
        .expect("spawn");
    assert!(out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let start = stderr.find('{').expect("JSON plan");
    let plan: serde_json::Value = serde_json::from_str(&stderr[start..]).unwrap();
    assert_eq!(plan["schema_version"], "xc.dry-run.v1");
    let tops = plan["operation"]["top_level"].as_array().expect("tops");
    let names: Vec<&str> = tops
        .iter()
        .map(|t| t["name"].as_str().expect("name"))
        .collect();
    assert!(names.contains(&"photos"), "{names:?}");
    assert!(names.contains(&"other"), "{names:?}");
    let photos = tops.iter().find(|t| t["name"] == "photos").unwrap();
    assert_eq!(photos["type"], "directory");
    assert!(photos["entries"].as_u64().unwrap() >= 12);
    assert_eq!(
        plan["operation"]["destination_rule"], "isolated",
        "multi-top restores isolated"
    );
}

/// The real unpack shows the block for multi-top archives on a terminal.
#[test]
fn real_run_shows_block_for_multi_top() {
    let dir = tempdir().unwrap();
    seed(dir.path());

    let (code, output) = run_pty(&["unpack", "multi.tar.zst", "--output", "m"], dir.path());
    assert_eq!(code, 0, "{output}");
    assert!(output.contains("xc: top-level entries:"), "{output}");
    assert!(output.contains("photos/ ("), "{output}");
    assert!(dir.path().join("m/photos/f0.txt").is_file());
}

/// … and stays silent for a clean single top: no extra listing pass worth
/// showing.
#[test]
fn real_run_silent_for_clean_single_top() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    fs::remove_dir_all(dir.path().join("other")).unwrap();
    assert_cmd::Command::cargo_bin("xc")
        .unwrap()
        .current_dir(dir.path())
        .args(["pack", "photos-src", "--output", "one.tar.zst", "-q"])
        .assert()
        .success();

    let (code, output) = run_pty(&["unpack", "one.tar.zst", "--output", "o"], dir.path());
    assert_eq!(code, 0, "{output}");
    assert!(!output.contains("top-level entries"), "{output}");
    assert!(!output.contains("xc: junk:"), "{output}");
    assert!(!output.contains("xc: conflicts"), "{output}");
    assert!(dir.path().join("o/photos-src/f0.txt").is_file());
}

/// Off a terminal the real run shows no block either.
#[test]
fn real_run_piped_has_no_block() {
    let dir = tempdir().unwrap();
    seed(dir.path());

    let out = std::process::Command::new(bin())
        .current_dir(dir.path())
        .args(["unpack", "multi.tar.zst", "--output", "m"])
        .output()
        .expect("spawn");
    assert!(out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(!stderr.contains("top-level entries"), "{stderr}");
}

/// The zip table feeds the same block.
#[test]
fn zip_dry_run_shows_tops() {
    let dir = tempdir().unwrap();
    seed(dir.path());
    assert_cmd::Command::cargo_bin("xc")
        .unwrap()
        .current_dir(dir.path())
        .args(["--zip", "photos-src", "z.zip", "-q"])
        .assert()
        .success();
    fs::rename(dir.path().join("photos-src"), dir.path().join("src")).unwrap();

    let (code, output) = run_pty(&["unpack", "z.zip", "--dry-run"], dir.path());
    assert_eq!(code, 0, "{output}");
    assert!(output.contains("xc: top-level entries:"), "{output}");
    assert!(output.contains("photos-src/ ("), "{output}");
}
