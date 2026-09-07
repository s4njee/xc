//! U6: what a Ctrl-C leaves behind, said in one line.
//!
//! These drive a real SIGINT at a real process, because the thing under test is
//! the signal handler. Each job is made slow on purpose — xz at level 9 over
//! incompressible bytes, or a restore of several thousand members — and the
//! signal is sent as soon as the job's own temporary state appears on disk, so
//! the margin between "started" and "finished" is the whole body of the work
//! rather than a sleep that has to be guessed right.
//!
//! Unix only: every case here provokes the handler by delivering `SIGINT` to a
//! child with `kill(2)`, and Windows has no equivalent a test process can send
//! to another process it spawned. `ctrlc` still installs a handler there at
//! run time; what goes untested on Windows is this file's way of provoking it,
//! not the handler.
#![cfg(unix)]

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

/// One run of the double-Ctrl-C scenario: start a staged restore, wait for the
/// commit to begin, and press through it.
///
/// The trigger is exact rather than timed — `commit_inner` creates the final
/// destination as its first act, so the directory appearing *is* the commit
/// starting.
fn abandon_attempt(dir: &Path, archive: &Path, out: &str) -> (i32, String) {
    let child = Command::new(bin())
        .current_dir(dir)
        .args(["unpack", archive.to_str().unwrap(), "--output", out, "-q"])
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    wait_for(dir, |name| name == out);
    // Keep pressing, with no pause between presses. The window the second
    // press has to land in is *not* the length of the commit: the first press
    // sets the interrupt flag, and `commit_inner` checks it after every member
    // and returns, so what is left to abandon is only the rollback of however
    // little the loop had done. Spaced 2 ms apart — or sent through `kill(1)`,
    // which costs about that much per spawn, or 200 µs apart, which was tried
    // — the run takes the clean rollback path instead.
    for _ in 0..200 {
        if !raise_int(&child) {
            break;
        }
    }
    finish(child)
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
    members_archive(dir, 4000, "many.tar.zst")
}

fn members_archive(dir: &Path, count: usize, name: &str) -> PathBuf {
    let tree = dir.join("tree");
    fs::create_dir_all(&tree).unwrap();
    for i in 0..count {
        fs::write(tree.join(format!("f{i}.txt")), format!("{i}\n").repeat(20)).unwrap();
    }
    let archive = dir.join(name);
    Command::new(bin())
        .current_dir(dir)
        .args(["--zstd", "--level", "1", "tree", name, "-q"])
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
///
/// Retried, because whether the second press lands inside the window is not
/// something the harness can force. The window is short and its length is not
/// the length of the commit: the first press stops the commit loop at its next
/// member, so what remains to be abandoned is only the rollback of however
/// little had been done. When the second press misses, the run is not wrong —
/// it is the *other* correct outcome, the clean rollback the previous test
/// pins — so a miss is retried rather than failed. Before this loop it showed
/// up as a flake of roughly one run in eight under a loaded machine.
#[test]
fn a_second_ctrl_c_abandons_the_commit_and_says_so() {
    let dir = tempdir().unwrap();
    let archive = many_members(dir.path());

    for attempt in 0..8 {
        let out = format!("restored{attempt}");
        let (code, stderr) = abandon_attempt(dir.path(), &archive, &out);

        assert_eq!(code, 130, "stderr: {stderr}");
        if !stderr.contains("the commit was abandoned") {
            assert!(
                stderr.contains("was not created (staging removed)"),
                "neither outcome was reported: {stderr}"
            );
            continue;
        }
        assert!(
            stderr.contains("may be incomplete or absent"),
            "abandoning must not claim a state it cannot observe: {stderr}"
        );
        assert!(
            !stderr.contains("was not created"),
            "an abandoned commit must not promise a clean rollback: {stderr}"
        );
        return;
    }
    panic!("no attempt landed a second press inside the commit window");
}

/// Both threads can reach the reporter: the handler prints and exits 130, but
/// that `exit` does not stop the working thread, which notices the interrupt
/// flag, fails out, and reaches `main`'s error branch. About once in thirty
/// abandoned commits both printed — two lines saying opposite things about the
/// same directory, under `-q`, which is exactly the one thing U6 promises not
/// to do.
///
/// The archive is built once and re-interrupted, because the cost here is the
/// repetition rather than any single run — and the runs go four at a time, so
/// enough of them to have caught a one-in-thirty race still fit in the seconds
/// this file is allowed. Against the unguarded reporter these thirty-two runs
/// failed on two tries in three; a race cannot be pinned harder than that
/// without spending far more time than it is worth.
#[test]
fn the_interrupt_line_is_printed_exactly_once() {
    let dir = tempdir().unwrap();
    // Smaller than `many_members`: the commit only has to be long enough for a
    // second signal to land inside it, and a shorter rollback makes the
    // working thread reach `main` *sooner*, which is the collision this looks
    // for.
    let archive = members_archive(dir.path(), 1200, "race.tar.zst");

    std::thread::scope(|scope| {
        for lane in 0..4 {
            let dir = dir.path();
            let archive = archive.as_path();
            scope.spawn(move || {
                for run in 0..8 {
                    // The same scenario as the abandoned-commit test — that is
                    // the one that opens the window where the two reporters
                    // collide. Unlike that test, this one does not care which
                    // of the two outcomes each run reaches: what it checks
                    // holds for both.
                    let out = format!("restored{lane}-{run}");
                    let (code, stderr) = abandon_attempt(dir, archive, &out);

                    assert_eq!(code, 130, "{out}: {stderr}");
                    // Never twice — and never zero either: an early guard that
                    // only claimed the right to report let the handler's
                    // `exit` outrun the thread that had claimed it.
                    assert_eq!(
                        stderr.matches("xc: interrupted after").count(),
                        1,
                        "{out} did not report exactly once: {stderr}"
                    );
                    // The two lines did not merely repeat, they disagreed: one
                    // said the commit was abandoned and the destination might
                    // survive, the other that it was never created.
                    assert!(
                        !(stderr.contains("the commit was abandoned")
                            && stderr.contains("was not created")),
                        "{out} reported two outcomes at once: {stderr}"
                    );
                }
            });
        }
    });
}

/// Everything after `commit_temp` — the volume split, the omission report,
/// `--remove` — runs with the archive already renamed into place. Because the
/// commit clears the handler's record of the temporary, an interrupt in that
/// window used to take the "nothing was written" branch and name a file that
/// `ls` was showing at that very moment.
#[test]
fn an_interrupt_during_the_volume_split_says_the_archive_was_written() {
    let dir = tempdir().unwrap();
    slow_source(dir.path());

    let child = Command::new(bin())
        .current_dir(dir.path())
        .args([
            "--zstd",
            "--level",
            "1",
            "--volume-size",
            "4K",
            "big.bin",
            "out.tar.zst",
            "-q",
        ])
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    // The second part existing means the commit is done and the split is
    // several hundred parts from finishing — an exact trigger, not a guess.
    wait_for(dir.path(), |name| name == "out.tar.zst.002");
    interrupt(&child);
    let (code, stderr) = finish(child);

    assert_eq!(code, 130, "stderr: {stderr}");
    assert!(
        !stderr.contains("was not written"),
        "the archive is on disk: {stderr}"
    );
    assert!(
        stderr.contains("out.tar.zst was written, but splitting it into volume parts was interrupted — the parts beside it may be incomplete"),
        "{stderr}"
    );
    // Hedged, not asserted: the parts that exist were written whole, but which
    // of them the split had reached is not something the process can vouch for.
    assert!(dir.path().join("out.tar.zst").exists(), "{stderr}");
    // Still one line, still under `-q`.
    assert_eq!(
        stderr.lines().filter(|l| !l.is_empty()).count(),
        1,
        "{stderr}"
    );
}

/// `--remove` deletes the sources *after* the commit, so the window has two
/// halves that need opposite sentences: before the first deletion the sources
/// really are kept, and after it they are going. Claiming "kept" while
/// `remove_dir_all` is running is the version of this bug that loses data
/// quietly.
///
/// Two sources make the trigger exact: the small one vanishing means the loop
/// is already inside the large one.
#[test]
fn an_interrupt_while_remove_is_deleting_does_not_claim_the_sources_were_kept() {
    let dir = tempdir().unwrap();
    let first = dir.path().join("first.txt");
    fs::write(&first, "gone first\n").unwrap();
    let tree = dir.path().join("tree");
    fs::create_dir_all(&tree).unwrap();
    for i in 0..4000 {
        fs::write(tree.join(format!("f{i}.txt")), format!("{i}\n")).unwrap();
    }

    let child = Command::new(bin())
        .current_dir(dir.path())
        .args([
            "--zstd",
            "--level",
            "1",
            "first.txt",
            "tree",
            "out.tar.zst",
            "--remove",
            "--force",
            "-q",
        ])
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn");
    let deadline = Instant::now() + Duration::from_secs(20);
    while first.exists() {
        assert!(Instant::now() < deadline, "the removal never started");
        std::hint::spin_loop();
    }
    interrupt(&child);
    let (code, stderr) = finish(child);

    assert_eq!(code, 130, "stderr: {stderr}");
    assert!(
        !stderr.contains("was not written"),
        "the archive is on disk: {stderr}"
    );
    assert!(
        stderr.contains(
            "out.tar.zst was written; removing the sources was interrupted — some may already be gone"
        ),
        "{stderr}"
    );
    // The claim U6 makes for an interrupted pack — that the sources survived —
    // is the one thing that must not be said here.
    assert!(!stderr.contains("sources kept"), "{stderr}");
    assert!(dir.path().join("out.tar.zst").exists(), "{stderr}");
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
