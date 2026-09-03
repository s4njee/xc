//! U10: a taken destination offers the free one.
//!
//! On a TTY, a taken *derived* destination prompts with the free name
//! instead of erroring; `Y` proceeds, `n` keeps the existing error. Off a
//! terminal, under `-q`, for explicit destinations, and for dry runs, the
//! error stands so scripts cannot be surprised. The answer is read from
//! the terminal, never stdin.
//!
//! Unix-only, like the U7 pty suite: the prompt needs a real terminal.

#![cfg(unix)]

use std::ffi::CString;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tempfile::tempdir;

fn bin() -> PathBuf {
    assert_cmd::cargo::cargo_bin("xc")
}

/// Run `xc` under a pty, delivering `reply` to the terminal's input queue
/// up front (the pty buffers it, so there is no race with the prompt), and
/// capture everything the terminal saw.
fn run_pty(args: &[&str], cwd: &Path, reply: Option<&[u8]>) -> (i32, String) {
    // SAFETY: `forkpty` forks; the child only calls async-signal-safe
    // operations before exec'ing, the same contract the U7 suite relies on.
    unsafe {
        let mut master: libc::c_int = -1;
        let mut ws: libc::winsize = std::mem::zeroed();
        ws.ws_col = 80;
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
        if let Some(reply) = reply {
            // The terminal holds this until the prompt reads it — writing
            // first cannot lose.
            let _ = f.write_all(reply);
        }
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
                Err(_) => break exit_code(wait(pid)),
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
        // `f` closes master here.
        (code, String::from_utf8_lossy(&out).to_string())
    }
}

unsafe fn wait(pid: libc::pid_t) -> libc::c_int {
    unsafe {
        let mut status = 0;
        libc::waitpid(pid, &mut status, 0);
        status
    }
}

fn exit_code(status: libc::c_int) -> i32 {
    if libc::WIFEXITED(status) {
        libc::WEXITSTATUS(status)
    } else {
        128 + libc::WTERMSIG(status)
    }
}

fn seed_photos(dir: &Path, content: &str) {
    let photos = dir.join("photos");
    fs::create_dir(&photos).unwrap();
    fs::write(photos.join("a.jpg"), content).unwrap();
}

fn pack_photos(dir: &Path) {
    assert_cmd::Command::cargo_bin("xc")
        .unwrap()
        .current_dir(dir)
        .args(["pack", "photos", "--output", "photos.tar.zst"])
        .assert()
        .success();
}

/// `Y` restores into the free name and leaves the taken one alone. The
/// plan line names the destination the run actually used.
#[test]
fn unpack_taken_derived_accepts_free_name() {
    let dir = tempdir().unwrap();
    seed_photos(dir.path(), "original\n");
    pack_photos(dir.path());

    let (code, output) = run_pty(&["unpack", "photos.tar.zst"], dir.path(), Some(b"y\n"));
    assert_eq!(code, 0, "{output}");
    assert!(
        output.contains("photos/ already exists — restore to photos-2/ instead? [Y/n]"),
        "{output}"
    );
    assert!(
        output.contains("plan: unpack photos.tar.zst → photos-2"),
        "{output}"
    );
    assert_eq!(
        fs::read(dir.path().join("photos-2/a.jpg")).unwrap(),
        b"original\n"
    );
    // The taken directory is untouched.
    assert_eq!(
        fs::read(dir.path().join("photos/a.jpg")).unwrap(),
        b"original\n"
    );
}

/// `n` keeps the existing error and exit code, and writes nothing.
#[test]
fn unpack_taken_derived_decline_keeps_error() {
    let dir = tempdir().unwrap();
    seed_photos(dir.path(), "original\n");
    pack_photos(dir.path());

    let (code, output) = run_pty(&["unpack", "photos.tar.zst"], dir.path(), Some(b"n\n"));
    assert_eq!(code, 1, "{output}");
    assert!(output.contains("already exists"), "{output}");
    assert!(!dir.path().join("photos-2").exists());
}

/// Just Enter accepts — the capital `Y` in `[Y/n]` is the default.
#[test]
fn unpack_empty_reply_accepts() {
    let dir = tempdir().unwrap();
    seed_photos(dir.path(), "original\n");
    pack_photos(dir.path());

    let (code, output) = run_pty(&["unpack", "photos.tar.zst"], dir.path(), Some(b"\n"));
    assert_eq!(code, 0, "{output}");
    assert!(dir.path().join("photos-2/a.jpg").is_file());
}

/// Gibberish re-asks (bounded); a later `n` still declines cleanly.
#[test]
fn unpack_gibberish_reprompts_then_decline() {
    let dir = tempdir().unwrap();
    seed_photos(dir.path(), "original\n");
    pack_photos(dir.path());

    let (code, output) = run_pty(
        &["unpack", "photos.tar.zst"],
        dir.path(),
        Some(b"maybe\nn\n"),
    );
    assert_eq!(code, 1, "{output}");
    assert!(output.contains("please answer y or n"), "{output}");
    assert!(!dir.path().join("photos-2").exists());
}

/// `-q` never prompts, even on a terminal: the error stands.
#[test]
fn unpack_quiet_never_prompts() {
    let dir = tempdir().unwrap();
    seed_photos(dir.path(), "original\n");
    pack_photos(dir.path());

    let (code, output) = run_pty(
        &["unpack", "photos.tar.zst", "-q"],
        dir.path(),
        Some(b"y\n"),
    );
    assert_eq!(code, 1, "{output}");
    assert!(output.contains("already exists"), "{output}");
    assert!(!output.contains("[Y/n]"), "{output}");
    assert!(!dir.path().join("photos-2").exists());
}

/// A destination the user named is literal: no prompt, even when the
/// terminal offers an answer.
#[test]
fn unpack_explicit_output_never_prompts() {
    let dir = tempdir().unwrap();
    seed_photos(dir.path(), "original\n");
    pack_photos(dir.path());

    let (code, output) = run_pty(
        &["unpack", "photos.tar.zst", "--output", "photos"],
        dir.path(),
        Some(b"y\n"),
    );
    assert_eq!(code, 1, "{output}");
    assert!(!output.contains("[Y/n]"), "{output}");
    assert!(!dir.path().join("photos-2").exists());
}

/// A dry run is inspection: it reports the collision instead of asking.
#[test]
fn unpack_dry_run_never_prompts() {
    let dir = tempdir().unwrap();
    seed_photos(dir.path(), "original\n");
    pack_photos(dir.path());

    let (code, output) = run_pty(
        &["unpack", "photos.tar.zst", "--dry-run"],
        dir.path(),
        Some(b"y\n"),
    );
    assert_eq!(code, 1, "{output}");
    assert!(!output.contains("[Y/n]"), "{output}");
}

/// The pack twin: `photos.tar.zst exists — write photos-2.tar.zst
/// instead?`, and `--force` is never what the prompt offers.
#[test]
fn pack_taken_derived_accepts_free_name() {
    let dir = tempdir().unwrap();
    seed_photos(dir.path(), "v1\n");
    pack_photos(dir.path());
    let first = fs::read(dir.path().join("photos.tar.zst")).unwrap();

    let (code, output) = run_pty(&["pack", "photos"], dir.path(), Some(b"y\n"));
    assert_eq!(code, 0, "{output}");
    assert!(
        output.contains("photos.tar.zst exists — write photos-2.tar.zst instead? [Y/n]"),
        "{output}"
    );
    assert!(!output.contains("--force"), "{output}");
    // The taken archive is untouched; the free one holds the new pack.
    assert_eq!(fs::read(dir.path().join("photos.tar.zst")).unwrap(), first);
    assert!(dir.path().join("photos-2.tar.zst").is_file());
}

/// Pack decline keeps the existing error.
#[test]
fn pack_taken_derived_decline_keeps_error() {
    let dir = tempdir().unwrap();
    seed_photos(dir.path(), "v1\n");
    pack_photos(dir.path());

    let (code, output) = run_pty(&["pack", "photos"], dir.path(), Some(b"n\n"));
    assert_eq!(code, 1, "{output}");
    assert!(output.contains("already exists"), "{output}");
    assert!(!dir.path().join("photos-2.tar.zst").exists());
}

/// An explicit pack destination is literal, prompt or no prompt.
#[test]
fn pack_explicit_output_never_prompts() {
    let dir = tempdir().unwrap();
    seed_photos(dir.path(), "v1\n");
    pack_photos(dir.path());

    let (code, output) = run_pty(
        &["pack", "photos", "--output", "photos.tar.zst"],
        dir.path(),
        Some(b"y\n"),
    );
    assert_ne!(code, 0, "{output}");
    assert!(!output.contains("[Y/n]"), "{output}");
    assert!(!dir.path().join("photos-2.tar.zst").exists());
}

/// Piped stdin cannot answer: without a terminal on stderr the error
/// stands, whatever stdin contains.
#[test]
fn piped_stdin_cannot_confirm() {
    let dir = tempdir().unwrap();
    seed_photos(dir.path(), "original\n");
    pack_photos(dir.path());

    let mut child = std::process::Command::new(bin())
        .current_dir(dir.path())
        .args(["unpack", "photos.tar.zst"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("spawn");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(b"y\ny\ny\n")
        .expect("write stdin");
    let out = child.wait_with_output().expect("wait");
    assert_eq!(out.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    assert!(stderr.contains("already exists"), "{stderr}");
    assert!(!stderr.contains("[Y/n]"), "{stderr}");
    assert!(!dir.path().join("photos-2").exists());
}

/// U19: a derived name over more than one source comes from the current
/// directory, so on a TTY the run confirms before writing. `Y` packs;
/// the plan line names the derived name with its clause.
#[test]
fn pack_multi_source_derived_confirms_before_writing() {
    let dir = tempdir().unwrap();
    seed_photos(dir.path(), "original\n");
    fs::create_dir(dir.path().join("junk")).unwrap();
    fs::write(dir.path().join("junk/b.txt"), b"b\n").unwrap();
    let here = dir
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let derived = format!("{here}.tar.zst");

    let (code, output) = run_pty(&["pack", "photos", "junk"], dir.path(), Some(b"y\n"));
    assert_eq!(code, 0, "{output}");
    assert!(
        output.contains(&format!("write {derived}? [Y/n]")),
        "{output}"
    );
    assert!(
        output.contains("(named after the current directory)"),
        "{output}"
    );
    assert!(dir.path().join(&derived).is_file());
}

/// `n` writes nothing and names `--output`.
#[test]
fn pack_multi_source_derived_decline_writes_nothing() {
    let dir = tempdir().unwrap();
    seed_photos(dir.path(), "original\n");
    fs::create_dir(dir.path().join("junk")).unwrap();
    fs::write(dir.path().join("junk/b.txt"), b"b\n").unwrap();
    let here = dir
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let derived = format!("{here}.tar.zst");

    let (code, output) = run_pty(&["pack", "photos", "junk"], dir.path(), Some(b"n\n"));
    assert_eq!(code, 1, "{output}");
    assert!(output.contains("--output"), "{output}");
    assert!(!dir.path().join(&derived).exists());
}

/// A single derived source needs no confirmation: the name comes from the
/// source itself, not the directory.
#[test]
fn pack_single_derived_never_prompts() {
    let dir = tempdir().unwrap();
    seed_photos(dir.path(), "original\n");

    let (code, output) = run_pty(&["pack", "photos"], dir.path(), Some(b"y\n"));
    assert_eq!(code, 0, "{output}");
    assert!(!output.contains("write photos.tar.zst?"), "{output}");
    assert!(dir.path().join("photos.tar.zst").is_file());
}

/// Non-TTY multi-source packs proceed as today: no prompt, derived name.
#[test]
fn pack_multi_source_derived_no_prompt_off_tty() {
    let dir = tempdir().unwrap();
    seed_photos(dir.path(), "original\n");
    fs::create_dir(dir.path().join("junk")).unwrap();
    fs::write(dir.path().join("junk/b.txt"), b"b\n").unwrap();
    let here = dir
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let derived = format!("{here}.tar.zst");

    assert_cmd::Command::cargo_bin("xc")
        .unwrap()
        .current_dir(dir.path())
        .args(["pack", "photos", "junk", "-q"])
        .assert()
        .success();
    assert!(dir.path().join(&derived).is_file());
}
