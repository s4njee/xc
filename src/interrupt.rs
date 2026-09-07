//! What a Ctrl-C interrupted, and what it left behind.
//!
//! U6: both interrupt paths exited 130 in silence, so the one thing the user
//! needed to know — whether the destination exists, and in what state — had to
//! be discovered with `ls`. The job registers what it is about to do; the
//! signal handler turns that registration into one line.
//!
//! `ctrlc` runs the handler on a thread of its own rather than in a real signal
//! context, so allocating, locking, and writing are all allowed here. What is
//! not allowed is blocking on a lock the working thread holds for long: the
//! entry counters are atomics for that reason, and the registration mutex is
//! only ever taken to read a few fields or to swap the whole record.

use crate::stats::{fmt_count, fmt_elapsed};
use indicatif::ProgressBar;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

/// A per-job stop signal.
///
/// The process-global `INTERRUPTED` flag in [`crate::archive`] answers "did
/// someone press Ctrl-C in this process", which is the only question a
/// single-job command-line run can ask. An embedder runs several jobs in one
/// process and needs to stop exactly one of them, so every job carries a token
/// of its own ([`crate::plan::Job::cancel`]) and the work loops consult it
/// alongside the global flag.
///
/// Cloning shares the flag: a `CancelToken` handed to a UI thread and the one
/// travelling on the `Job` are the same signal. Tripping it is one-way — a
/// cancelled job is finished, not paused (a pause gate is a later story).
#[derive(Clone, Debug, Default)]
pub struct CancelToken(Arc<AtomicBool>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// Ask the job carrying this token to stop at its next check point.
    ///
    /// Safe to call from any thread, including a signal handler thread, and
    /// safe to call more than once.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }

    /// Whether two handles name the same signal rather than merely two
    /// untripped tokens. Used to take exactly one token off the live list when
    /// a job ends; `PartialEq` is deliberately not implemented, because
    /// comparing two tokens by *state* is a different and much more tempting
    /// question with a much worse answer.
    pub fn same_signal(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// What the job was doing, and the facts that change what stopping it means.
#[derive(Debug, Clone)]
pub enum Activity {
    Pack {
        dest: PathBuf,
        /// `--remove` deletes the sources only after a successful pack, so an
        /// interrupt leaves them — which is worth saying, because it is the
        /// flag whose failure mode people fear.
        remove_sources: bool,
    },
    Unpack {
        dest: PathBuf,
        /// Without `--in-place` the promise is all-or-nothing and the answer is
        /// simply "nothing". With it the destination is genuinely half-built,
        /// and the count is the only way to say how half.
        in_place: bool,
    },
}

/// How much of the work survived the interrupt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Left {
    /// The staging tree or partial archive was removed before exit.
    Cleaned,
    /// A second Ctrl-C landed inside the commit, which is the one window where
    /// stopping cannot be made clean.
    AbandonedCommit,
    /// The destination was already renamed into place. What the key press
    /// caught was one of the steps that only run *after* a successful write —
    /// the volume split, the omission report, `--remove` — so the archive is
    /// on disk and `Cleaned`'s "was not written" would be a lie. Which of
    /// those steps it was is carried by `PHASE`, because each leaves the
    /// filesystem in a different shape.
    Committed,
}

/// The destination does not exist yet; an interrupt here leaves nothing.
const PHASE_BUILDING: u8 = 0;
/// `commit_temp` renamed the temporary into place: complete and readable.
const PHASE_WRITTEN: u8 = 1;
/// Mid `volume::split`: the whole archive *and* some of its parts are on disk.
const PHASE_SPLITTING: u8 = 2;
/// The split finished, which removes the unsplit archive — so the destination
/// path is deliberately gone and only the numbered parts remain.
const PHASE_SPLIT: u8 = 3;
/// `--remove` has stopped asking and started deleting the sources.
const PHASE_REMOVING: u8 = 4;

/// No verdict has been published yet.
const VERDICT_UNSET: u8 = u8::MAX;

struct Registration {
    activity: Activity,
    started: Instant,
    /// The live bar, so the message lands under a finished frame rather than
    /// through the middle of one. `None` unless a bar is actually being drawn:
    /// plain and off hold a hidden bar that would swallow the line.
    bar: Option<ProgressBar>,
}

static CURRENT: Mutex<Option<Registration>> = Mutex::new(None);
static ENTRIES: AtomicU64 = AtomicU64::new(0);
static TOTAL: AtomicU64 = AtomicU64::new(0);
static COMMIT_WARNED: AtomicBool = AtomicBool::new(false);
/// One report per job. The handler thread reports and then exits 130, but that
/// `exit` does not stop the working thread, which can reach `main`'s error
/// branch and report too — printing two lines that said opposite things about
/// once in thirty abandoned commits, even under `-q`. A mutex rather than a
/// flag because the losing thread has to *wait* for the winner's line — see
/// [`report`].
static REPORTED: Mutex<bool> = Mutex::new(false);
/// How far past "still writing" the job had got when the key was pressed.
static PHASE: AtomicU8 = AtomicU8::new(PHASE_BUILDING);
/// The handler's verdict, published *before* the flag the working thread
/// watches, so whichever of the two prints first prints the same sentence.
static VERDICT: AtomicU8 = AtomicU8::new(VERDICT_UNSET);
/// Milliseconds from the job's start to the key press, stamped before the
/// handler starts deleting anything. Removing a large staging tree takes real
/// time — 1.4 s for 8,000 files — and reporting that as part of the run said
/// the interrupt happened at 2.9 s when the user pressed Ctrl-C at 1.6 s.
static STAMP_MS: AtomicU64 = AtomicU64::new(u64::MAX);

/// Declare what an interrupt would be interrupting. Called once per job,
/// before any work starts.
pub fn register(activity: Activity) {
    ENTRIES.store(0, Ordering::Relaxed);
    TOTAL.store(0, Ordering::Relaxed);
    COMMIT_WARNED.store(false, Ordering::Relaxed);
    if let Ok(mut reported) = REPORTED.lock() {
        *reported = false;
    }
    PHASE.store(PHASE_BUILDING, Ordering::SeqCst);
    VERDICT.store(VERDICT_UNSET, Ordering::SeqCst);
    STAMP_MS.store(u64::MAX, Ordering::Relaxed);
    if let Ok(mut slot) = CURRENT.lock() {
        *slot = Some(Registration {
            activity,
            started: Instant::now(),
            bar: None,
        });
    }
}

/// Hand the renderer's bar over so the message can be placed below it. A bar
/// that is not drawn is not registered: `ProgressBar::hidden` swallows output.
pub fn attach_bar(bar: &ProgressBar, drawn: bool) {
    if !drawn {
        return;
    }
    if let Ok(mut slot) = CURRENT.lock()
        && let Some(reg) = slot.as_mut()
    {
        reg.bar = Some(bar.clone());
    }
}

pub fn detach_bar() {
    if let Ok(mut slot) = CURRENT.lock()
        && let Some(reg) = slot.as_mut()
    {
        reg.bar = None;
    }
}

/// One more member is on disk. Deliberately not the progress counter: that one
/// stops being maintained when the display is off, and an interrupt has to be
/// answerable at any verbosity.
pub fn note_entry() {
    ENTRIES.fetch_add(1, Ordering::Relaxed);
}

/// The member total, when it is known before the restore starts. Only the
/// `--in-place` path validates the whole archive up front, so only it can
/// report "X of Y entries"; a staged restore streams and learns the count by
/// finishing, which an interrupt by definition did not do.
pub fn set_total(total: u64) {
    TOTAL.store(total, Ordering::Relaxed);
}

/// Record when the key was pressed, before the handler does anything slow.
/// Idempotent: a second Ctrl-C reports the first one's timing, which is the
/// moment the user actually asked to stop.
pub fn stamp() {
    if let Ok(slot) = CURRENT.lock()
        && let Some(reg) = slot.as_ref()
    {
        let ms = reg
            .started
            .elapsed()
            .as_millis()
            .min(u128::from(u64::MAX - 1)) as u64;
        let _ = STAMP_MS.compare_exchange(u64::MAX, ms, Ordering::Relaxed, Ordering::Relaxed);
    }
}

/// The destination is renamed into place and complete. Everything after this
/// point — the volume split, the omission report, `--remove` — runs with a real
/// archive on disk, so an interrupt there must stop claiming there is none.
pub fn mark_written() {
    PHASE.store(PHASE_WRITTEN, Ordering::SeqCst);
}

/// Splitting the committed archive into numbered parts. Both the whole file
/// and a prefix of the parts exist while this runs.
pub fn mark_splitting_volumes() {
    PHASE.store(PHASE_SPLITTING, Ordering::SeqCst);
}

/// The split is done, which deleted the unsplit archive. The destination path
/// is meant to be absent now, so `mark_written`'s wording would misname things.
pub fn mark_split() {
    PHASE.store(PHASE_SPLIT, Ordering::SeqCst);
}

/// `--remove` has stopped asking and started deleting.
pub fn mark_removing_sources() {
    PHASE.store(PHASE_REMOVING, Ordering::SeqCst);
}

/// What an interrupt right now would have left, judged from the phase alone.
/// The handler overrides this for the one case a phase cannot see — a second
/// Ctrl-C inside an unpack's commit — through [`record`].
pub fn verdict() -> Left {
    match VERDICT.load(Ordering::SeqCst) {
        VERDICT_UNSET => match PHASE.load(Ordering::SeqCst) {
            PHASE_BUILDING => Left::Cleaned,
            _ => Left::Committed,
        },
        code => decode(code),
    }
}

/// Publish the handler's verdict. Called before `INTERRUPTED` is set, so a
/// working thread that notices the interrupt and races ahead to `main`'s error
/// branch describes the same state the handler would have. First writer wins:
/// what the *first* honoured Ctrl-C found is what gets described.
pub fn record(left: Left) {
    let _ = VERDICT.compare_exchange(
        VERDICT_UNSET,
        encode(left),
        Ordering::SeqCst,
        Ordering::SeqCst,
    );
}

fn encode(left: Left) -> u8 {
    match left {
        Left::Cleaned => 0,
        Left::AbandonedCommit => 1,
        Left::Committed => 2,
    }
}

fn decode(code: u8) -> Left {
    match code {
        1 => Left::AbandonedCommit,
        2 => Left::Committed,
        _ => Left::Cleaned,
    }
}

/// True once the commit window has already absorbed one Ctrl-C.
pub fn commit_warned() -> bool {
    COMMIT_WARNED.load(Ordering::Relaxed)
}

/// The first Ctrl-C inside a commit or its rollback.
///
/// The key press *is* honoured: the commit loop checks after every member and
/// stops at the next one, then puts back everything it had moved. What it will
/// not do is stop halfway through that undo. Rolling several thousand members
/// back takes long enough to look like a hang, which is what this line is for.
pub fn warn_committing() {
    if COMMIT_WARNED.swap(true, Ordering::Relaxed) {
        return;
    }
    emit("xc: finishing the commit; press Ctrl-C again to abandon it".to_string());
}

/// One line saying what stopped and what it left. Printed even under `-q`:
/// this is the state of the user's filesystem, not progress chatter.
pub fn report(left: Left) {
    // Exactly one line per job. Both the handler thread and the working thread
    // legitimately arrive here — the handler's `exit(130)` does not stop the
    // worker — and unguarded they sometimes both printed, which under `-q`
    // meant two contradictory lines and nothing else to arbitrate them.
    //
    // The lock is held across the whole report rather than just the flag flip.
    // A bare `swap` guard is not enough: the handler calls `exit(130)` the
    // instant this returns, so a loser that returned early could kill the
    // process while the winner was still formatting, and the run printed no
    // interrupt line at all. Blocking here makes the loser wait for the
    // winner's line to reach the fd before the exit can happen.
    let mut reported = match REPORTED.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    };
    if *reported {
        return;
    }
    *reported = true;
    let Ok(slot) = CURRENT.lock() else {
        emit("xc: interrupted".to_string());
        return;
    };
    let Some(reg) = slot.as_ref() else {
        // Nothing registered — an interrupt outside a job. Still better than
        // the silence this story was written about.
        emit("xc: interrupted".to_string());
        return;
    };
    let took = match STAMP_MS.load(Ordering::Relaxed) {
        u64::MAX => fmt_elapsed(reg.started.elapsed()),
        ms => fmt_elapsed(std::time::Duration::from_millis(ms)),
    };
    let body = describe(&reg.activity, left);
    let line = format!("xc: interrupted after {took} — {body}");
    let mut line = line;
    if let Some(bar) = reg.bar.as_ref() {
        // `abandon`, not `finish`: `finish` snaps the position to the length,
        // so the persisted frame would read `[############] 100%` beside
        // `5.70 MiB / 19.07 MiB` — a completed bar over a job that did not
        // complete. Abandoning keeps the frame the interrupt actually caught.
        bar.abandon();
        // The abandoned frame ends without a newline on this draw target, so
        // the message would otherwise start mid-bar: `| 00:00:01xc: interr…`.
        line.insert(0, '\n');
    }
    emit(line);
}

fn describe(activity: &Activity, left: Left) -> String {
    match activity {
        Activity::Pack {
            dest,
            remove_sources,
        } => {
            let kept = if *remove_sources {
                "; sources kept"
            } else {
                ""
            };
            match left {
                Left::Cleaned => format!(
                    "{} was not written (partial file removed){kept}",
                    crate::shell::quote(dest)
                ),
                // Unreachable in practice: a pack commits with a single
                // `rename`, which is atomic, and never opens a commit window.
                Left::AbandonedCommit => format!(
                    "{} is in an unknown state — the commit was abandoned{kept}",
                    crate::shell::quote(dest)
                ),
                // Past the rename. `volume::split`, the omission report and
                // `--remove` all run here, and each leaves a different shape
                // of filesystem — the old "was not written" contradicted all
                // three, most visibly by naming an archive that `ls` showed.
                Left::Committed => match PHASE.load(Ordering::SeqCst) {
                    // The split writes parts beside the whole archive and
                    // deletes the archive last, so both are on disk now.
                    // Hedged like the abandoned commit: which parts are
                    // complete is not something this process can vouch for.
                    PHASE_SPLITTING => format!(
                        "{} was written, but splitting it into volume parts was interrupted — the parts beside it may be incomplete{kept}",
                        crate::shell::quote(dest)
                    ),
                    // The split removed the unsplit archive on its way out, so
                    // naming `dest` as present would send the user looking for
                    // a file that is supposed to be gone.
                    PHASE_SPLIT => format!(
                        "{} was written and split into volume parts{kept}",
                        crate::shell::quote(dest)
                    ),
                    // The one window where the sources are not simply kept.
                    // How many are already gone is not knowable from here.
                    PHASE_REMOVING => format!(
                        "{} was written; removing the sources was interrupted — some may already be gone",
                        crate::shell::quote(dest)
                    ),
                    _ => format!(
                        "{} was written and is complete{kept}",
                        crate::shell::quote(dest)
                    ),
                },
            }
        }
        Activity::Unpack {
            dest,
            in_place: true,
        } => {
            format!(
                "stopped after {}; {} is incomplete",
                entries_phrase(),
                crate::shell::quote(dest)
            )
        }
        Activity::Unpack {
            dest,
            in_place: false,
        } => match left {
            Left::Cleaned => format!(
                "{} was not created (staging removed)",
                crate::shell::quote(dest)
            ),
            // Deliberately hedged, because the outcome here is genuinely a
            // race. `exit` from this thread does not stop the working thread:
            // it keeps running through libc's teardown, usually notices its
            // staging is gone, and completes the rollback — so the observed
            // result is most often that the destination vanishes, and
            // sometimes that a partial one is left. Claiming either would be
            // wrong most of the time it mattered.
            Left::AbandonedCommit => format!(
                "the commit was abandoned after {}; {} may be incomplete or absent — unpack again into a fresh directory",
                entries_phrase(),
                crate::shell::quote(dest)
            ),
            // Unreachable today: only `commit_temp` — the pack path — marks a
            // commit. A staged restore commits through the journal, which can
            // still roll itself back, so it stays `Cleaned`.
            Left::Committed => format!(
                "{} was created; the interrupt landed after the restore finished",
                crate::shell::quote(dest)
            ),
        },
    }
}

/// "1,204 of 3,027 entries" when the total is known (the `--in-place`
/// prevalidation pass counted the archive before writing anything), otherwise
/// the honest count-up it can give.
fn entries_phrase() -> String {
    let done = ENTRIES.load(Ordering::Relaxed);
    match TOTAL.load(Ordering::Relaxed) {
        0 => format!("{} entries", fmt_count(done)),
        total => format!("{} of {} entries", fmt_count(done), fmt_count(total)),
    }
}

/// Straight to the file descriptor. `eprintln!` panics on a closed stderr,
/// which is a poor way to end a run that was already being cut short.
fn emit(line: String) {
    let _ = writeln!(io::stderr(), "{line}");
    let _ = io::stderr().flush();
}
