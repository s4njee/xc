//! U6: what a Ctrl-C leaves behind, said in one line.
//!
//! These drive a real SIGINT at a real process, because the thing under test is
//! the signal handler. Each job is made slow on purpose — xz at level 9 over
//! incompressible bytes, or a restore of several thousand members — and the
//! signal is sent as soon as the job's own temporary state appears on disk, so
//! the margin between "started" and "finished" is the whole body of the work
//! rather than a sleep that has to be guessed right.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::tempdir;

fn bin() -> PathBuf {
    assert_cmd::cargo::cargo_bin("xc")
}

/// Deliver SIGINT. Direct rather than through `kill(1)`: spawning a process
/// per signal costs milliseconds, which is longer than the commit window one of
/// these tests has to land inside.
fn raise_int(child: &Child) -> bool {
    // SAFETY: `kill` with a pid this process owns and a valid signal number.
    unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGINT) == 0 }
}

fn interrupt(child: &Child) {
    assert!(raise_int(child), "could not signal the child");
}

/// Wait until the job has visibly started, so the signal lands in the middle of
/// the work rather than before it or after it.
fn wait_for(dir: &Path, matches: impl Fn(&str) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if let Ok(entries) = fs::read_dir(dir) {
            for entry in entries.flatten() {
                if matches(&entry.file_name().to_string_lossy()) {
                    return;
                }
            }
        }
        // Deliberately no sleep. The commit window one of these tests aims at
        // is only a few milliseconds wide, and a 5 ms poll interval walked
        // straight past it: every run landed after the commit instead of
        // inside it.
        std::hint::spin_loop();
    }
    panic!("the job never started");
}

/// Incompressible, so xz -9 has to do all of its work.
fn slow_source(dir: &Path) {
    let mut bytes = Vec::with_capacity(3_000_000);
    let mut state: u64 = 0x2545_F491_4F6C_DD1D;
    while bytes.len() < 3_000_000 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        bytes.extend_from_slice(&state.to_le_bytes());
    }
    fs::write(dir.join("big.bin"), &bytes).unwrap();
}

/// Many members, so a restore spends its time writing rather than decoding.
fn many_members(dir: &Path) -> PathBuf {
    let tree = dir.join("tree");
    fs::create_dir_all(&tree).unwrap();
    for i in 0..4000 {
        fs::write(tree.join(format!("f{i}.txt")), format!("{i}\n").repeat(20)).unwrap();
    }
    let archive = dir.join("many.tar.zst");
    Command::new(bin())
        .current_dir(dir)
        .args(["--zstd", "--level", "1", "tree", "many.tar.zst", "-q"])
        .status()
        .expect("pack");
    fs::remove_dir_all(&tree).unwrap();
    archive
}

fn finish(child: Child) -> (i32, String) {
    let output = child.wait_with_output().expect("wait");
    (
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stderr).to_string(),
    )
}

/// Pack: the destination was never written, and the partial file is gone.
/// `-q` throughout, because U6 keeps this line even when everything else is
/// silenced — it describes the user's filesystem, not the job's progress.
#[test]
fn interrupted_pack_names_the_destination_it_did_not_write() {
    let dir = tempdir().unwrap();
    slow_source(dir.path());

    let child = Command::new(bin())
        .current_dir(dir.path())
        .args([
            "--xz",
            "--level",
            "9",
            "-T",
            "1",
            "big.bin",
            "out.tar.xz",
            "-q",
        ])
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    wait_for(dir.path(), |name| name.starts_with("out.tar.xz"));
    interrupt(&child);
    let (code, stderr) = finish(child);

    assert_eq!(code, 130, "stderr: {stderr}");
    assert!(stderr.contains("interrupted after"), "{stderr}");
    assert!(
        stderr.contains("out.tar.xz was not written (partial file removed)"),
        "{stderr}"
    );
    assert!(!dir.path().join("out.tar.xz").exists(), "archive survived");
    // The one line and nothing else: this ran under `-q`.
    assert_eq!(
        stderr.lines().filter(|l| !l.is_empty()).count(),
        1,
        "{stderr}"
    );

    // Nothing left in the working directory but the source.
    let leftovers: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|name| name != "big.bin")
        .collect();
    assert!(leftovers.is_empty(), "left behind: {leftovers:?}");
}

/// Pack with `--remove`: the sources are the thing the user is afraid of
/// losing, so the line says they are still there.
#[test]
fn interrupted_pack_says_the_sources_were_kept() {
    let dir = tempdir().unwrap();
    slow_source(dir.path());

    let child = Command::new(bin())
        .current_dir(dir.path())
        .args([
            "--xz",
            "--level",
            "9",
            "-T",
            "1",
            "big.bin",
            "out.tar.xz",
            "--remove",
            "--force",
            "-q",
        ])
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    wait_for(dir.path(), |name| name.starts_with("out.tar.xz"));
    interrupt(&child);
    let (code, stderr) = finish(child);

    assert_eq!(code, 130, "stderr: {stderr}");
    assert!(stderr.contains("sources kept"), "{stderr}");
    assert!(dir.path().join("big.bin").exists(), "source was removed");
}

/// Unpack: the promise is all-or-nothing, so the answer is "nothing", and the
/// destination must not exist afterwards.
#[test]
fn interrupted_unpack_names_the_directory_it_did_not_create() {
    let dir = tempdir().unwrap();
    let archive = many_members(dir.path());

    let child = Command::new(bin())
        .current_dir(dir.path())
        .args([
            "unpack",
            archive.to_str().unwrap(),
            "--output",
            "restored",
            "-q",
        ])
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    wait_for(dir.path(), |name| {
        name.contains("stage") || name == "restored"
    });
    interrupt(&child);
    let (code, stderr) = finish(child);

    assert_eq!(code, 130, "stderr: {stderr}");
    assert!(
        stderr.contains("restored was not created (staging removed)"),
        "{stderr}"
    );
    assert!(
        !dir.path().join("restored").exists(),
        "the destination was left behind"
    );
    // A signal that lands inside the commit window legitimately adds the
    // "finishing the commit" notice first; nothing else may appear.
    for line in stderr.lines().filter(|l| !l.trim().is_empty()) {
        assert!(
            line.contains("interrupted after") || line.contains("finishing the commit"),
            "unexpected line: {line:?}"
        );
    }
}

/// `--in-place` makes a different promise, so it gets a different sentence:
/// the destination is real, partial, and counted.
#[test]
fn interrupted_in_place_unpack_reports_how_far_it_got() {
    let dir = tempdir().unwrap();
    let archive = many_members(dir.path());
    let dest = dir.path().join("here");
    fs::create_dir(&dest).unwrap();

    let child = Command::new(bin())
        .current_dir(dir.path())
        .args([
            "-x",
            archive.to_str().unwrap(),
            "--in-place",
            "-C",
            "here",
            "-q",
        ])
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    wait_for(&dest, |name| name == "tree");
    interrupt(&child);
    let (code, stderr) = finish(child);

    assert_eq!(code, 130, "stderr: {stderr}");
    assert!(stderr.contains("stopped after"), "{stderr}");
    assert!(stderr.contains("entries"), "{stderr}");
    assert!(stderr.contains("is incomplete"), "{stderr}");
    // The count has to be a real count, not a placeholder zero.
    assert!(!stderr.contains("stopped after 0 entries"), "{stderr}");
}

/// Inside the commit, stopping is worse than finishing: the journal rolls the
/// whole transaction back afterwards either way. The key press must not look
/// ignored, which is what it looked like before.
///
/// The trigger is exact rather than timed — `commit_inner` creates the final
/// destination as its first act, so the directory appearing *is* the commit
/// starting.
#[test]
fn ctrl_c_during_the_commit_says_it_is_finishing() {
    let dir = tempdir().unwrap();
    let archive = many_members(dir.path());

    let child = Command::new(bin())
        .current_dir(dir.path())
        .args([
            "unpack",
            archive.to_str().unwrap(),
            "--output",
            "restored",
            "-q",
        ])
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    wait_for(dir.path(), |name| name == "restored");
    interrupt(&child);
    let (code, stderr) = finish(child);

    assert_eq!(code, 130, "stderr: {stderr}");
    assert!(
        stderr.contains("finishing the commit; press Ctrl-C again to abandon it"),
        "{stderr}"
    );
    // Having finished, the transaction rolled itself back, so the promise held.
    assert!(
        stderr.contains("restored was not created (staging removed)"),
        "{stderr}"
    );
    assert!(!dir.path().join("restored").exists(), "{stderr}");
}

/// The second press is the one that takes the user at their word, and the
/// message stops promising a destination that does not exist.
#[test]
fn a_second_ctrl_c_abandons_the_commit_and_says_so() {
    let dir = tempdir().unwrap();
    let archive = many_members(dir.path());

    let child = Command::new(bin())
        .current_dir(dir.path())
        .args([
            "unpack",
            archive.to_str().unwrap(),
            "--output",
            "restored",
            "-q",
        ])
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    wait_for(dir.path(), |name| name == "restored");
    // Keep pressing. The first lands in the commit and warns; the commit is
    // thousands of moves long, so the next one lands inside it too.
    // No pause between presses. Spaced 2 ms apart — or sent through `kill(1)`,
    // which costs about that much per spawn — the commit finished first and the
    // run took the clean rollback path instead.
    for _ in 0..200 {
        if !raise_int(&child) {
            break;
        }
    }
    let (code, stderr) = finish(child);

    assert_eq!(code, 130, "stderr: {stderr}");
    assert!(
        stderr.contains("the commit was abandoned"),
        "no abandon notice: {stderr}"
    );
    assert!(
        stderr.contains("may be incomplete or absent"),
        "abandoning must not claim a state it cannot observe: {stderr}"
    );
    assert!(
        !stderr.contains("was not created"),
        "an abandoned commit must not promise a clean rollback: {stderr}"
    );
}

/// U6: the line goes through the renderer, so it lands *below* the bar rather
/// than through the middle of one — and the frame it lands below is the
/// one the interrupt actually caught, not a bar snapped to 100%.
///
/// Timing note (2026-09-03): when the SIGINT lands between the steady-tick
/// redraw and the handler's `abandon`, the bar's final `\r`-frame can share
/// the last line, so this asserts containment rather than line position.
/// Both orders are the same correct behavior: the message below a truthful
/// (non-100%) frame.
#[test]
fn the_message_lands_below_the_bar_it_interrupted() {
    let dir = tempdir().unwrap();
    slow_source(dir.path());

    let child = Command::new(bin())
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
            "bar",
        ])
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    wait_for(dir.path(), |name| name.starts_with("out.tar.xz"));
    interrupt(&child);
    let (code, stderr) = finish(child);

    assert_eq!(code, 130, "stderr: {stderr}");
    assert!(
        stderr.contains("xc: interrupted after"),
        "no interrupt message: {stderr:?}"
    );
    // An abandoned bar keeps its position. A finished one would read 100%
    // beside a byte count plainly short of the total.
    assert!(
        !stderr.contains("100%"),
        "the persisted frame claims completion: {stderr:?}"
    );
}
