//! Progress as a stream of typed [`Event`]s.
//!
//! Long operations report through a [`Progress`] handle. It turns what the
//! engine does into events and hands each one to an [`Observer`] the caller
//! supplies; a default handle reports nowhere. The engine never draws
//! anything: the CLI's terminal display is one observer, and a GUI is
//! another. [`channel`] gives a queue that never blocks the job, for callers
//! that read events on another thread. [`Meter`] turns events into rate,
//! percentage and ratio the same way for every caller.
//!
//! See `docs/events.md` for the event order of each operation.
//!
//! # Example
//!
//! Read events on another thread and keep a [`Meter`] of them.
//!
//! ```
//! use std::time::Instant;
//! use xc_core::progress::{self, Event, Meter, Progress};
//!
//! let (sender, events) = progress::channel();
//! let progress = Progress::new(std::sync::Arc::new(sender));
//! let reader = std::thread::spawn(move || {
//!     let mut meter = Meter::new(Instant::now());
//!     // Ends when the job drops its last handle.
//!     for event in events {
//!         meter.apply(&event, Instant::now());
//!     }
//!     meter.percent()
//! });
//! // What a job does as it works:
//! progress.start(Some(100));
//! progress.file(std::path::Path::new("a"), Some(100));
//! progress.reader(&[0u8; 100][..]).read_to_end(&mut Vec::new())?;
//! progress.file_done();
//! progress.finish();
//! drop(progress);
//! assert_eq!(reader.join().unwrap(), Some(100));
//! # use std::io::Read;
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

use crate::diagnostics::Warning;
use crate::questions::Question;
use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// Something that happened in a job. Byte and entry counters are cumulative,
/// so a consumer that misses some events still sees correct totals. In JSON
/// an event is `{"event": "<name>", "data": ...}`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "event", content = "data", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Event {
    /// Inputs are known. `bytes` is the payload the job expects to read, when
    /// it can be known exactly; it never changes afterwards.
    Totals {
        /// Entries the job will process, when known (not reported yet).
        entries: Option<u64>,
        /// Payload bytes the job will read, when known exactly.
        bytes: Option<u64>,
    },
    /// An entry (a source file, an archive member or a stream) started.
    /// `id` counts entries from 1 within the job.
    EntryStarted {
        /// Counts entries from 1 within the job.
        id: u64,
        /// The source path, member name or stream.
        path: PathBuf,
        /// Its payload size, when known.
        size: Option<u64>,
    },
    /// The entry with `id` finished; `entries_done` counts finished entries.
    EntryFinished {
        /// The entry's ID from [`Event::EntryStarted`].
        id: u64,
        /// How it ended.
        outcome: EntryOutcome,
        /// Entries finished so far, of any outcome.
        entries_done: u64,
    },
    /// Cumulative payload bytes read and archive or stream bytes written.
    /// Both only grow.
    Bytes {
        /// Payload bytes read.
        input: u64,
        /// Archive or stream bytes written.
        output: u64,
    },
    /// The job entered a phase. Entry progress pauses until the next entry.
    Phase(Phase),
    /// A condition worth reporting that does not stop the job.
    Warning(Warning),
    /// The job is waiting for an answer; see [`crate::questions`].
    Question(Question),
    /// The job's work is complete. Always the last event of a successful job.
    Finished(Summary),
}

impl Event {
    /// Events a lagging consumer may miss without losing information,
    /// because later events carry the same cumulative counters.
    fn is_coalescible(&self) -> bool {
        matches!(
            self,
            Self::Bytes { .. } | Self::EntryStarted { .. } | Self::EntryFinished { .. }
        )
    }
}

/// How an entry ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum EntryOutcome {
    /// Every byte of the entry was processed.
    Done,
    /// The entry failed and the job went on without it (`keep_going`).
    Failed,
    /// The job left the entry out, as a conflict policy or answer said.
    Skipped,
}

/// Final counters of a completed job.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Summary {
    /// Payload bytes read.
    pub input: u64,
    /// Archive or stream bytes written.
    pub output: u64,
    /// Entries finished.
    pub entries: u64,
}

/// A named stage of a job. Phases that run inside an external helper
/// report no live byte counts; see [`Phase::is_external`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Phase {
    /// Finding inputs, so totals are not known yet; or reading an
    /// archive's list of entries ([`crate::browse::ArchiveIndex`]).
    Scanning,
    /// Reading inputs and encoding them.
    Compressing,
    /// All input was read; the encoder is flushing what it buffered.
    FinishingCompression,
    /// Writing indexes, headers or trailers after the last entry.
    FinalizingArchive,
    /// Writing a sparse member's data after its map.
    WritingSparseMember,
    /// Copying inputs to a staging directory for RARLAB's `rar`.
    StagingForRar,
    /// RARLAB's `rar` is compressing the staged inputs.
    CompressingWithRar,
    /// RARLAB's `rar` is testing the archive it wrote.
    VerifyingRar,
    /// Reading an archive's members, to list or test them.
    Reading,
    /// Extracting an archive's members.
    Extracting,
    /// Decompressing a stream.
    Decompressing,
}

impl Phase {
    /// An English label, as the CLI shows it.
    pub fn label(self) -> &'static str {
        match self {
            Self::Scanning => "Scanning",
            Self::Compressing => "Compressing",
            Self::FinishingCompression => "Finishing compression",
            Self::FinalizingArchive => "Finalizing archive",
            Self::WritingSparseMember => "Writing sparse member",
            Self::StagingForRar => "Staging inputs for rar",
            Self::CompressingWithRar => "Compressing with rar",
            Self::VerifyingRar => "Verifying RAR archive",
            Self::Reading => "Reading",
            Self::Extracting => "Extracting",
            Self::Decompressing => "Decompressing",
        }
    }

    /// Work in this phase happens in an external program, so live input
    /// counts, rate and ratio are unavailable from here on.
    pub fn is_external(self) -> bool {
        matches!(
            self,
            Self::StagingForRar | Self::CompressingWithRar | Self::VerifyingRar
        )
    }
}

/// Receives a job's events, in order, on the thread that runs the job.
/// It must return quickly; [`channel`] hands events to another thread
/// without ever blocking the job.
pub trait Observer: Send + Sync {
    /// Handle one event.
    fn event(&self, event: Event);
}

impl<F: Fn(Event) + Send + Sync> Observer for F {
    fn event(&self, event: Event) {
        self(event);
    }
}

struct Shared {
    observer: Arc<dyn Observer>,
    input: AtomicU64,
    output: AtomicU64,
    next_entry: AtomicU64,
    current_entry: AtomicU64,
    entries_done: AtomicU64,
}

impl Shared {
    fn bytes(&self) {
        self.observer.event(Event::Bytes {
            input: self.input.load(Ordering::Relaxed),
            output: self.output.load(Ordering::Relaxed),
        });
    }
}

/// A cheap, clonable handle that reports one job's progress to an
/// [`Observer`]. Clones share the job's counters.
#[derive(Clone, Default)]
pub struct Progress(Option<Arc<Shared>>);

impl Progress {
    /// Report to `observer`.
    pub fn new(observer: Arc<dyn Observer>) -> Self {
        Self(Some(Arc::new(Shared {
            observer,
            input: AtomicU64::new(0),
            output: AtomicU64::new(0),
            next_entry: AtomicU64::new(0),
            current_entry: AtomicU64::new(0),
            entries_done: AtomicU64::new(0),
        })))
    }

    fn with(&self, f: impl FnOnce(&Shared)) {
        if let Some(shared) = &self.0 {
            f(shared);
        }
    }

    /// Inputs are known; compression starts. `total` is the expected
    /// payload.
    pub fn start(&self, total: Option<u64>) {
        self.begin(total, Phase::Compressing);
    }

    /// Inputs are known; the job's main `phase` starts. `total` is the
    /// expected input, when it can be known.
    pub fn begin(&self, total: Option<u64>, phase: Phase) {
        self.with(|s| {
            s.observer.event(Event::Totals {
                entries: None,
                bytes: total,
            });
            s.observer.event(Event::Phase(phase));
        });
    }

    /// A new entry is being read. `size` is its expected length, when known.
    pub fn file(&self, path: &Path, size: Option<u64>) {
        self.with(|s| {
            let id = s.next_entry.fetch_add(1, Ordering::Relaxed) + 1;
            s.current_entry.store(id, Ordering::Relaxed);
            s.observer.event(Event::EntryStarted {
                id,
                path: path.to_owned(),
                size,
            });
        });
    }

    /// The current entry has been read completely.
    pub fn file_done(&self) {
        self.entry_finished(EntryOutcome::Done);
    }

    /// The current entry failed and the job goes on without it.
    pub fn file_failed(&self) {
        self.entry_finished(EntryOutcome::Failed);
    }

    /// The job left the current entry out.
    pub fn file_skipped(&self) {
        self.entry_finished(EntryOutcome::Skipped);
    }

    fn entry_finished(&self, outcome: EntryOutcome) {
        self.with(|s| {
            let entries_done = s.entries_done.fetch_add(1, Ordering::Relaxed) + 1;
            s.observer.event(Event::EntryFinished {
                id: s.current_entry.load(Ordering::Relaxed),
                outcome,
                entries_done,
            });
        });
    }

    fn add_input(&self, bytes: u64) {
        if bytes != 0 {
            self.with(|s| {
                s.input.fetch_add(bytes, Ordering::Relaxed);
                s.bytes();
            });
        }
    }

    /// An external program has consumed `bytes` input bytes in total.
    pub fn external_input(&self, bytes: u64) {
        self.with(|s| {
            s.input.fetch_max(bytes, Ordering::Relaxed);
            s.bytes();
        });
    }

    fn add_output(&self, bytes: u64) {
        if bytes != 0 {
            self.with(|s| {
                s.output.fetch_add(bytes, Ordering::Relaxed);
                s.bytes();
            });
        }
    }

    /// The job entered `phase`.
    pub fn phase(&self, phase: Phase) {
        self.with(|s| s.observer.event(Event::Phase(phase)));
    }

    /// The job's work is complete.
    pub fn finish(&self) {
        self.with(|s| {
            s.observer.event(Event::Finished(Summary {
                input: s.input.load(Ordering::Relaxed),
                output: s.output.load(Ordering::Relaxed),
                entries: s.entries_done.load(Ordering::Relaxed),
            }));
        });
    }

    /// Report a warning as part of this job's event stream.
    pub fn warn(&self, warning: Warning) {
        self.with(|s| s.observer.event(Event::Warning(warning)));
    }

    /// Count bytes read through `inner` as input of the current entry.
    pub fn reader<R>(&self, inner: R) -> Input<R> {
        Input {
            inner,
            progress: self.clone(),
        }
    }

    /// Count bytes written through `inner` as output.
    pub fn writer<W>(&self, inner: W) -> Output<W> {
        Output {
            inner,
            progress: self.clone(),
        }
    }
}

/// A reader that counts the payload bytes it reads; see [`Progress::reader`].
pub struct Input<R> {
    /// The reader counted.
    pub inner: R,
    progress: Progress,
}

impl<R: Read> Read for Input<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        crate::check_interrupt()?;
        let n = self.inner.read(buf)?;
        self.progress.add_input(n as u64);
        Ok(n)
    }
}

/// A writer that counts the bytes it writes; see [`Progress::writer`].
pub struct Output<W> {
    inner: W,
    progress: Progress,
}

impl<W: Write> Write for Output<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        crate::check_interrupt()?;
        let n = self.inner.write(buf)?;
        self.progress.add_output(n as u64);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// How many entry and byte events wait for a lagging consumer before newer
/// ones are dropped. Other events are always queued.
pub const QUEUE_CAPACITY: usize = 1024;

struct Queue {
    events: VecDeque<Event>,
    dropped: u64,
    closed: bool,
}

struct Channel {
    queue: Mutex<Queue>,
    ready: Condvar,
}

impl Channel {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// A queue between a job and a consumer on another thread. Sending never
/// blocks: a byte event replaces a byte event still waiting at the back,
/// and while [`QUEUE_CAPACITY`] events wait, new entry and byte events are
/// dropped. Because their counters are cumulative, the next delivered one
/// is still correct. Totals, phases, warnings and `Finished` are never
/// dropped.
pub fn channel() -> (Sender, Receiver) {
    let channel = Arc::new(Channel {
        queue: Mutex::new(Queue {
            events: VecDeque::new(),
            dropped: 0,
            closed: false,
        }),
        ready: Condvar::new(),
    });
    (Sender(channel.clone()), Receiver(channel))
}

/// The job's end of a [`channel`]. Dropping it ends the stream.
pub struct Sender(Arc<Channel>);

impl Observer for Sender {
    fn event(&self, event: Event) {
        let mut queue = self.0.lock();
        if let (Event::Bytes { .. }, Some(last @ Event::Bytes { .. })) =
            (&event, queue.events.back_mut())
        {
            *last = event;
        } else if event.is_coalescible() && queue.events.len() >= QUEUE_CAPACITY {
            queue.dropped += 1;
            return;
        } else {
            queue.events.push_back(event);
        }
        drop(queue);
        self.0.ready.notify_one();
    }
}

impl Drop for Sender {
    fn drop(&mut self) {
        self.0.lock().closed = true;
        self.0.ready.notify_all();
    }
}

/// The consumer's end of a [`channel`].
pub struct Receiver(Arc<Channel>);

impl Receiver {
    /// The next event, waiting for one. `None` once the job's sender is gone
    /// and every event was received.
    pub fn recv(&self) -> Option<Event> {
        let mut queue = self.0.lock();
        loop {
            if let Some(event) = queue.events.pop_front() {
                return Some(event);
            }
            if queue.closed {
                return None;
            }
            queue = self
                .0
                .ready
                .wait(queue)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }

    /// The next event if one is waiting, without blocking.
    pub fn try_recv(&self) -> Option<Event> {
        self.0.lock().events.pop_front()
    }

    /// The next event, waiting at most `timeout`.
    pub fn recv_timeout(&self, timeout: Duration) -> Option<Event> {
        let deadline = Instant::now() + timeout;
        let mut queue = self.0.lock();
        loop {
            if let Some(event) = queue.events.pop_front() {
                return Some(event);
            }
            let now = Instant::now();
            if queue.closed || now >= deadline {
                return None;
            }
            queue = self
                .0
                .ready
                .wait_timeout(queue, deadline - now)
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .0;
        }
    }

    /// How many entry and byte events were dropped because the consumer
    /// lagged.
    pub fn dropped(&self) -> u64 {
        self.0.lock().dropped
    }
}

impl Iterator for Receiver {
    type Item = Event;

    fn next(&mut self) -> Option<Event> {
        self.recv()
    }
}

/// The entry a [`Meter`] is following.
#[derive(Clone, Debug)]
pub struct ActiveEntry {
    /// The entry's ID.
    pub id: u64,
    /// Its path or name.
    pub path: PathBuf,
    /// Its payload size, when known.
    pub expected: Option<u64>,
    /// Payload bytes read for this entry so far.
    pub read: u64,
    /// The entry finished.
    pub done: bool,
}

/// Rate, percentage and ratio computed from events, so the CLI and a GUI
/// report the same numbers.
#[derive(Clone, Debug)]
pub struct Meter {
    /// Payload bytes read so far.
    pub input: u64,
    /// Archive or stream bytes written so far.
    pub output: u64,
    /// The total payload, when known.
    pub expected: Option<u64>,
    /// The entry in progress, if any.
    pub entry: Option<ActiveEntry>,
    /// Entries finished.
    pub entries_done: u64,
    /// The current phase.
    pub phase: Phase,
    /// An external helper does the work, so live rates are unavailable.
    pub external: bool,
    /// Smoothed input throughput in bytes per second.
    pub rate: Option<f64>,
    /// When the inputs became known.
    pub started: Instant,
    sampled_at: Instant,
    sampled_bytes: u64,
}

/// The shortest interval over which [`Meter::sample`] measures a rate.
pub const SAMPLE: Duration = Duration::from_millis(120);

impl Meter {
    /// A meter for a job that starts at `now`.
    pub fn new(now: Instant) -> Self {
        Self {
            input: 0,
            output: 0,
            expected: None,
            entry: None,
            entries_done: 0,
            phase: Phase::Scanning,
            external: false,
            rate: None,
            started: now,
            sampled_at: now,
            sampled_bytes: 0,
        }
    }

    /// Update the counters from `event`.
    pub fn apply(&mut self, event: &Event, now: Instant) {
        match event {
            Event::Totals { bytes, .. } => {
                self.expected = *bytes;
                self.started = now;
                self.sampled_at = now;
            }
            Event::EntryStarted { id, path, size } => {
                self.entry = Some(ActiveEntry {
                    id: *id,
                    path: path.clone(),
                    expected: *size,
                    read: 0,
                    done: false,
                });
            }
            Event::EntryFinished {
                id, entries_done, ..
            } => {
                self.entries_done = *entries_done;
                if let Some(entry) = self.entry.as_mut().filter(|entry| entry.id == *id) {
                    entry.done = true;
                }
            }
            Event::Bytes { input, output } => {
                let read = input.saturating_sub(self.input);
                if let Some(entry) = &mut self.entry {
                    entry.read += read;
                }
                self.input = self.input.max(*input);
                self.output = self.output.max(*output);
            }
            Event::Phase(phase) => {
                self.entry = None;
                self.phase = *phase;
                self.external |= phase.is_external();
            }
            Event::Finished(summary) => {
                self.input = self.input.max(summary.input);
                self.output = self.output.max(summary.output);
                self.entries_done = summary.entries;
            }
            Event::Warning(_) | Event::Question(_) => {}
        }
    }

    /// Fold the input read since the last sample into the smoothed rate,
    /// once at least [`SAMPLE`] has passed.
    pub fn sample(&mut self, now: Instant) {
        if self.external {
            return;
        }
        let elapsed = now.duration_since(self.sampled_at);
        if elapsed >= SAMPLE && self.input != self.sampled_bytes {
            let sample = (self.input - self.sampled_bytes) as f64 / elapsed.as_secs_f64();
            self.rate = Some(self.rate.map_or(sample, |old| old * 0.7 + sample * 0.3));
            self.sampled_bytes = self.input;
            self.sampled_at = now;
        }
    }

    /// Whole percent of the expected input read, never above 100.
    pub fn percent(&self) -> Option<u64> {
        self.expected
            .filter(|&expected| expected > 0)
            .map(|expected| (u128::from(self.input) * 100 / u128::from(expected)).min(100) as u64)
    }

    /// Output as a fraction of input so far; provisional while encoders
    /// buffer. `None` until both are nonzero, and for external helpers.
    pub fn live_ratio(&self) -> Option<f64> {
        (!self.external && self.input != 0 && self.output != 0)
            .then(|| self.output as f64 / self.input as f64)
    }

    /// Output as a fraction of input. `None` before any input.
    pub fn ratio(&self) -> Option<f64> {
        (self.input != 0).then(|| self.output as f64 / self.input as f64)
    }

    /// Estimated time to read the rest of the input at the current rate.
    pub fn eta(&self) -> Option<Duration> {
        let remaining = self.expected?.checked_sub(self.input)?;
        let rate = self.rate.filter(|rate| *rate > 0.0)?;
        Some(Duration::from_secs_f64(remaining as f64 / rate))
    }

    /// Average input rate since the totals were known, for a final summary.
    /// `None` when an external helper did the work.
    pub fn average_rate(&self, now: Instant) -> Option<f64> {
        (!self.external)
            .then(|| self.input as f64 / now.duration_since(self.started).as_secs_f64().max(0.001))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bytes(input: u64, output: u64) -> Event {
        Event::Bytes { input, output }
    }

    #[test]
    fn meter_tracks_entries_rates_and_ratios() {
        let start = Instant::now();
        let mut meter = Meter::new(start);
        let started = |id, size| Event::EntryStarted {
            id,
            path: PathBuf::from(format!("{id}")),
            size: Some(size),
        };
        let finished = |id| Event::EntryFinished {
            id,
            outcome: EntryOutcome::Done,
            entries_done: id,
        };
        meter.apply(
            &Event::Totals {
                entries: None,
                bytes: Some(1_000),
            },
            start,
        );
        meter.apply(&started(1, 0), start);
        meter.apply(&finished(1), start);
        assert!(meter.entry.as_ref().unwrap().done);
        assert_eq!(meter.percent(), Some(0));
        assert_eq!(meter.live_ratio(), None);

        meter.apply(&started(2, 999), start);
        meter.apply(&bytes(333, 0), start);
        meter.sample(start + SAMPLE);
        assert!((meter.rate.unwrap() - 2_775.0).abs() < 0.001);
        meter.apply(&bytes(999, 0), start);
        meter.sample(start + SAMPLE * 2);
        assert!((meter.rate.unwrap() - 3_607.5).abs() < 0.001);
        assert_eq!(meter.percent(), Some(99));
        assert!(!meter.entry.as_ref().unwrap().done);
        meter.apply(&finished(2), start);

        meter.apply(&started(3, 1), start);
        assert_eq!(meter.entry.as_ref().unwrap().read, 0);
        meter.apply(&bytes(1_000, 55), start);
        assert_eq!(meter.percent(), Some(100));
        assert_eq!(meter.entry.as_ref().unwrap().read, 1);
        assert!((meter.live_ratio().unwrap() - 0.055).abs() < 1e-9);
        meter.apply(&Event::Phase(Phase::CompressingWithRar), start);
        assert!(meter.external && meter.entry.is_none());
        assert_eq!(meter.live_ratio(), None);
    }

    #[test]
    fn channel_never_blocks_and_keeps_important_events() {
        let (sender, receiver) = channel();
        sender.event(Event::Totals {
            entries: None,
            bytes: Some(10),
        });
        for id in 1..=(QUEUE_CAPACITY as u64 * 3) {
            sender.event(Event::EntryStarted {
                id,
                path: PathBuf::new(),
                size: None,
            });
            sender.event(bytes(id, id));
            sender.event(bytes(id, id + 1));
        }
        sender.event(Event::Phase(Phase::FinalizingArchive));
        sender.event(Event::Finished(Summary {
            input: 1,
            output: 2,
            entries: 3,
        }));
        drop(sender);
        assert!(receiver.dropped() > 0);
        let events: Vec<Event> = receiver.collect();
        assert!(events.len() <= QUEUE_CAPACITY + 2);
        assert!(matches!(events[0], Event::Totals { .. }));
        assert_eq!(
            events[events.len() - 2],
            Event::Phase(Phase::FinalizingArchive)
        );
        assert!(matches!(events.last(), Some(Event::Finished(_))));
        // A byte event replaces the one waiting behind it.
        assert!(
            !events
                .windows(2)
                .any(|pair| matches!(pair, [Event::Bytes { .. }, Event::Bytes { .. }]))
        );
    }
}
