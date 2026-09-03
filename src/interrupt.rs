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
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;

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
}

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
