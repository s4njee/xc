//! One-line, phase-aware progress on stderr for interactive commands.

use crate::cli::ProgressMode;
use crate::error::{Error, safe_message};
use crate::plan::Job;
use indicatif::{HumanBytes, ProgressBar, ProgressDrawTarget, ProgressStyle};
use std::fmt::{self, Display};
use std::io::{self, IsTerminal, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Totals discovered by a background walk, so a stream that has already started
/// writing can still show a percentage.
///
/// The pack path deliberately does not walk before it writes — that is what
/// lets the first member reach the archive immediately on a large tree. The
/// count therefore runs alongside the job and the bar is promoted from spinner
/// to percentage the moment it lands. A tree that never finishes counting keeps
/// the spinner, which is honest: `xc` genuinely does not know how far along it
/// is.
#[derive(Default)]
pub struct Counter {
    bytes: AtomicU64,
    entries: AtomicU64,
    ready: AtomicBool,
    /// Set when the job finishes first. The walk checks it between entries so
    /// a cancelled count stops touching the filesystem promptly.
    cancelled: AtomicBool,
}

impl Counter {
    fn total(&self) -> Option<(u64, u64)> {
        self.ready.load(Ordering::Acquire).then(|| {
            (
                self.bytes.load(Ordering::Relaxed),
                self.entries.load(Ordering::Relaxed),
            )
        })
    }

    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Relaxed);
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed)
    }

    fn publish(&self, bytes: u64, entries: u64) {
        self.bytes.store(bytes, Ordering::Relaxed);
        self.entries.store(entries, Ordering::Relaxed);
        // Release so a reader that sees `ready` also sees the two stores.
        self.ready.store(true, Ordering::Release);
    }
}

/// Walk `sources` on a background thread and publish the totals.
///
/// Errors are swallowed on purpose: this is a display aid, and a tree the real
/// walk will reject should fail with *that* walk's message, not with a
/// progress-thread diagnostic that arrives first and names the wrong thing.
pub fn count_in_background(
    sources: &[PathBuf],
    dereference: bool,
    exclude: &[String],
    exclude_from: &[PathBuf],
    junk: bool,
) -> Arc<Counter> {
    let counter = Arc::new(Counter::default());
    let handle = Arc::clone(&counter);
    // Owned copies: the walk outlives the borrow of the job that described it.
    let sources = sources.to_vec();
    let exclude = exclude.to_vec();
    let exclude_from = exclude_from.to_vec();
    std::thread::spawn(move || {
        let mut bytes = 0u64;
        let mut entries = 0u64;
        // Inodes whose data has already been charged. A hard link's data is
        // written once — the second and later names get a link header with no
        // payload — so charging it once is what makes the total the bar
        // divides by the same number the writer will report reading, and the
        // same number the receipt calls the input (U3/U4).
        //
        // This table is the counter's own. The real walk keeps an equivalent
        // one, but it lives on another thread and is being mutated as it
        // writes; sharing it would be a race for a display aid. It costs
        // nothing on the ordinary tree because `hard_link_id` answers `None`
        // for a file with a single name, which is nearly all of them.
        let mut charged = std::collections::HashSet::new();
        let options = crate::source::WalkOptions {
            dereference,
            exclude: &exclude,
            exclude_from: &exclude_from,
            // Counting must not abort on an unreadable path; the real walk
            // decides what a partial tree means.
            allow_partial: true,
            // Same options as the real walk, junk filter included, so the
            // promoted total agrees with what gets written (U1/U12).
            junk,
        };
        let walked = crate::source::walk_stream(&sources, &options, |entry| {
            if handle.is_cancelled() {
                return Err(Error::Interrupted);
            }
            entries += 1;
            if entry.snapshot.is_file() {
                let shared = !dereference
                    && entry
                        .snapshot
                        .hard_link_id()
                        .is_some_and(|inode| !charged.insert(inode));
                if !shared {
                    bytes += entry.snapshot.len();
                }
            }
            Ok(())
        });
        if walked.is_ok() && !handle.is_cancelled() {
            handle.publish(bytes, entries);
        }
    });
    counter
}

/// Which part of a job an event describes.
///
/// The command line spells these as the bar's prefix word (`Compressing`,
/// `Restoring`); a program wants a value it can match on, so the same
/// transitions are published here as an enum. [`Phase::from_label`] is the
/// bridge, which is what lets the existing `set_phase("Scanning")` calls in the
/// writers drive both surfaces without a second set of call sites.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phase {
    /// Walking the sources to learn what there is to do.
    Scanning,
    /// Reading sources and writing archive bytes.
    #[default]
    Packing,
    /// Reading archive bytes and writing files.
    Extracting,
    /// Reading an archive without writing anything (list, info).
    Reading,
    /// Checking an archive's contents against its checksums.
    Verifying,
    /// The bytes are written; the destination is being committed.
    Finalizing,
    /// The job is over. Exactly one event carries this phase, and it is the
    /// last event a sink receives for that job.
    Done,
}

impl Phase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Scanning => "scanning",
            Self::Packing => "packing",
            Self::Extracting => "extracting",
            Self::Reading => "reading",
            Self::Verifying => "verifying",
            Self::Finalizing => "finalizing",
            Self::Done => "done",
        }
    }

    /// Map a renderer prefix word onto a phase. Unknown words keep the phase
    /// the job already had, so a new prefix in a writer cannot silently
    /// downgrade a sink's phase to something wrong.
    fn from_label(label: &str, current: Phase) -> Phase {
        match label {
            "Scanning" => Self::Scanning,
            "Compressing" => Self::Packing,
            "Restoring" => Self::Extracting,
            "Reading" => Self::Reading,
            "Checking" | "Verifying" => Self::Verifying,
            "Finalizing" => Self::Finalizing,
            _ => current,
        }
    }
}

/// One progress sample, as a program rather than a terminal wants it.
///
/// Every count is cumulative for the job. `bytes_total` and `entries_total`
/// are `None` until the background walk lands (the pack side does not walk
/// before it writes, so a total genuinely is not known at the start) and never
/// go back to `None` afterwards. `bytes_done` never decreases.
#[derive(Debug, Clone, Default)]
pub struct ProgressEvent {
    pub phase: Phase,
    /// Source bytes read (packing) or archive bytes consumed (reading).
    pub bytes_done: u64,
    pub bytes_total: Option<u64>,
    pub entries_done: u64,
    pub entries_total: Option<u64>,
    /// Archive bytes produced so far. Zero on the read side.
    pub compressed_bytes: u64,
    pub current_path: Option<String>,
}

/// Where structured progress goes.
///
/// Implementations are called from the working thread, in the middle of the
/// job, at most about four times a second plus once on every phase change and
/// once at the end. Two rules follow from that: do not block (a slow sink slows
/// the archive), and do not call back into the job that is reporting.
pub trait ProgressSink: Send + Sync {
    fn on_progress(&self, event: &ProgressEvent);
}

/// A `Job`-shaped holder for an optional [`ProgressSink`].
///
/// `Job` is `Clone + Debug`, and `Arc<dyn ProgressSink>` is neither derivable
/// as `Debug` nor meaningful in a plan dump, so the handle wraps it and prints
/// as a placeholder.
#[derive(Clone, Default)]
pub struct SinkHandle(Option<Arc<dyn ProgressSink>>);

impl SinkHandle {
    pub fn new(sink: Arc<dyn ProgressSink>) -> Self {
        Self(Some(sink))
    }

    pub fn is_attached(&self) -> bool {
        self.0.is_some()
    }

    fn get(&self) -> Option<Arc<dyn ProgressSink>> {
        self.0.clone()
    }
}

impl fmt::Debug for SinkHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Some(_) => f.write_str("SinkHandle(attached)"),
            None => f.write_str("SinkHandle(none)"),
        }
    }
}

/// The sink is called at most this often, apart from phase changes and the
/// final frame, which are never dropped. The handoff asks for ~4 Hz.
const SINK_INTERVAL: Duration = Duration::from_millis(250);

pub struct Progress {
    bar: Option<ProgressBar>,
    state: Arc<Mutex<CompressionState>>,
    /// Duplicated from the shared state so `log_entry` can branch without
    /// taking the lock on every verbose line.
    render: Render,
}

#[derive(Default)]
struct CompressionState {
    uncompressed: u64,
    compressed: u64,
    current: String,
    /// Members written so far — the secondary counter. Bytes alone mislead on
    /// a tree of many small files, entries alone mislead on a few large ones,
    /// so the bar shows both.
    entries: u64,
    /// Set once the background walk lands. Lives here rather than on
    /// `Progress` so the readers and writers, which already share this state,
    /// can promote the bar without a wider refactor.
    counter: Option<Arc<Counter>>,
    /// Totals, cached the moment they are observed. Once the bar is
    /// determinate it never goes back to a spinner: a percentage that
    /// disappears is worse than one that never appeared.
    total: Option<(u64, u64)>,
    started: Option<Instant>,
    render: Render,
    /// When the last `plain` line was printed, and at which decile, so the
    /// next one waits for whichever comes later.
    last_plain: Option<(Instant, u64)>,
    /// When the bar's message was last composed. indicatif rate-limits the
    /// *draw*, not the work of building what it draws, and `refresh` runs on
    /// every read chunk and every member — millions of times on a large tree.
    last_render: Option<Instant>,
    /// Set by `Drop` for the one frame that persists in the scrollback. That
    /// line is a summary rather than a progress sample, so it drops the
    /// redundant `x / x` and spends the width on the totals the receipt also
    /// reports.
    finishing: bool,
    /// Where structured events go, in `Render::Sink`.
    sink: Option<Arc<dyn ProgressSink>>,
    /// What the job is doing now, for the sink. Kept beside the bar's prefix
    /// rather than derived from it, because the prefix is display text.
    phase: Phase,
    /// When the last event was handed to the sink. `None` forces the next
    /// refresh to emit, which is how a phase change jumps the rate limiter.
    last_sink_emit: Option<Instant>,
    /// The largest `bytes_done` already published. A total that arrives late
    /// starts clamping a figure that was previously reported raw, and a
    /// progress bar that goes backwards is worse than one that overshoots.
    emitted_bytes: u64,
}

impl Progress {
    /// An indeterminate stream display. Unlike a percentage bar it does not
    /// need to traverse every source before writing the first archive member.
    /// The pack-side display. Verbose output goes through `bar.println`, so a
    /// live bar and `-v` coexist here.
    pub fn compression(job: &Job) -> Self {
        Self::build_with(job.progress, "Compressing", false, job.progress_sink.get())
    }

    /// The read-side display: `unpack`, `check`, `info`.
    ///
    /// A live bar is stepped down to `plain` under `--verbose` because several
    /// extraction paths `eprintln!` straight to stderr — skip reasons, in-place
    /// failures — and those would tear a redrawing bar. Making them print
    /// through the renderer instead is U5's remaining work.
    pub fn spinner(job: &Job) -> Self {
        Self::build_with(
            job.progress,
            "Restoring",
            job.verbosity() > 0,
            job.progress_sink.get(),
        )
    }

    /// The read-side display for commands that inspect rather than restore:
    /// `info` and `list`. They dispatch without building a `Job`, so they pass
    /// the mode directly.
    pub fn inspecting(mode: ProgressMode) -> Self {
        Self::build(mode, "Reading", false)
    }

    /// For callers that carry flags rather than a `Job` (the 7z path).
    pub fn spinner_flags(quiet: bool, verbose: u8) -> Self {
        let mode = if quiet {
            ProgressMode::Off
        } else {
            ProgressMode::Auto
        };
        Self::build(mode, "Restoring", verbose > 0)
    }

    /// One construction path for every mode — U5's "one renderer".
    fn build(mode: ProgressMode, prefix: &str, verbose_tears_the_bar: bool) -> Self {
        Self::build_with(mode, prefix, verbose_tears_the_bar, None)
    }

    /// As [`Progress::build`], but a job that carries a [`ProgressSink`] gets
    /// the third render mode: no terminal output at all, structured events
    /// instead. It is a *mode*, not a decoration on the bar — an embedder owns
    /// its own display, and two of them competing for stderr is the tearing U5
    /// spent a story removing.
    fn build_with(
        mode: ProgressMode,
        prefix: &str,
        verbose_tears_the_bar: bool,
        sink: Option<Arc<dyn ProgressSink>>,
    ) -> Self {
        let state = Arc::new(Mutex::new(CompressionState::default()));
        if let Some(sink) = sink {
            // A hidden bar, exactly as `Render::Plain` uses: every accounting
            // path in this file is gated on `bar.is_some()`, so the counters
            // and the background walk keep working while `refresh` builds
            // events instead of drawing.
            {
                let mut locked = state.lock().expect("progress state poisoned");
                locked.render = Render::Sink;
                locked.started = Some(Instant::now());
                locked.phase = Phase::from_label(prefix, Phase::default());
                locked.sink = Some(sink);
            }
            let progress = Self {
                bar: Some(ProgressBar::hidden()),
                state,
                render: Render::Sink,
            };
            // One event before any work, so a UI can show the phase it is in
            // rather than an empty bar until the first 250 ms elapses.
            progress.refresh();
            return progress;
        }
        let mut render = render_for(mode);
        if render == Render::Bar && verbose_tears_the_bar {
            render = Render::Plain;
        }
        if render == Render::Off {
            return Self {
                bar: None,
                state,
                render,
            };
        }
        {
            let mut locked = state.lock().expect("progress state poisoned");
            locked.render = render;
            locked.started = Some(Instant::now());
        }
        if render == Render::Plain {
            // Hidden rather than absent: every accounting path is gated on
            // `bar.is_some()`, so a hidden bar keeps the numbers flowing while
            // `refresh` prints sentences instead of drawing.
            return Self {
                bar: Some(ProgressBar::hidden()),
                state,
                render,
            };
        }
        let bar = ProgressBar::new_spinner();
        let template = if colors_enabled() {
            "{spinner:.green} {prefix:>12} {wide_msg} | {elapsed_precise}"
        } else {
            "{spinner} {prefix:>12} {wide_msg} | {elapsed_precise}"
        };
        bar.set_style(
            ProgressStyle::with_template(template)
                .unwrap_or_else(|_| ProgressStyle::default_spinner()),
        );
        bar.set_prefix(prefix.to_string());
        // `--progress bar` means the bar, even into a pipe. indicatif's own
        // stderr target hides itself off a terminal — correct for `auto`, and
        // a silent no-op for someone who asked for the bar by name.
        if !io::stderr().is_terminal() {
            // `term_like` alone installs *no* rate limiter, unlike indicatif's
            // own stderr target. Without the explicit hz, packing 391,845
            // files wrote 117 MB of redraws into the pipe. 20 Hz matches what
            // a terminal would have got.
            bar.set_draw_target(ProgressDrawTarget::term_like_with_hz(
                Box::new(ForcedStderr),
                20,
            ));
        }
        bar.enable_steady_tick(Duration::from_millis(80));
        // U6: an interrupt message has to land under the last frame rather
        // than through the middle of one, which needs the bar itself. Only the
        // drawn bar is handed over — a hidden one swallows what it is given.
        crate::interrupt::attach_bar(&bar, true);
        let progress = Self {
            bar: Some(bar),
            state,
            render,
        };
        progress.refresh();
        progress
    }

    pub fn inc(&self, n: u64) {
        record_input(&self.bar, &self.state, n);
    }

    pub fn set_message(&self, msg: impl Display) {
        // Formatting the member name and sanitizing it costs two allocations
        // and a scan of the path. With no bar to draw, nothing ever reads the
        // result -- so do not build it. On a 391k-member restore this was
        // ~800k allocations thrown away.
        if self.bar.is_none() {
            return;
        }
        set_current(&self.bar, &self.state, safe_message(&msg.to_string()));
    }

    /// Declare a total that is already known, making the bar determinate at
    /// once.
    ///
    /// The read paths need no background walk: the total is the size of the
    /// archive on disk, and the position is compressed bytes consumed before
    /// the decoder. An entry total is not known up front, so entries render as
    /// a plain count rather than a fraction.
    pub fn set_total_bytes(&self, bytes: u64) {
        if self.bar.is_none() || bytes == 0 {
            return;
        }
        let mut state = self.state.lock().expect("progress state poisoned");
        state.total = Some((bytes, 0));
        state.started.get_or_insert_with(Instant::now);
        if let Some(bar) = &self.bar {
            bar.set_length(bytes);
            if self.render == Render::Bar {
                bar.set_style(determinate_style());
            }
        }
    }

    /// Attach a background count. The bar stays a spinner until it lands.
    pub fn attach_counter(&self, counter: Arc<Counter>) {
        if self.bar.is_none() {
            // Nothing will draw it, so nothing should walk for it either.
            counter.cancel();
            return;
        }
        let mut state = self.state.lock().expect("progress state poisoned");
        state.counter = Some(counter);
        state.started = Some(Instant::now());
    }

    /// One archive member finished. Cheap enough to call per entry.
    pub fn entry_done(&self) {
        if self.bar.is_none() {
            return;
        }
        self.state.lock().expect("progress state poisoned").entries += 1;
    }

    pub fn set_phase(&self, phase: impl Into<String>) {
        let phase = phase.into();
        if self.render == Render::Sink {
            {
                let mut state = self.state.lock().expect("progress state poisoned");
                let next = Phase::from_label(&phase, state.phase);
                if next == state.phase {
                    return;
                }
                state.phase = next;
                // A phase change is never rate-limited away: it is the one
                // sample that says the job moved to a different kind of work.
                state.last_sink_emit = None;
            }
            self.refresh();
            return;
        }
        if let Some(bar) = &self.bar {
            bar.set_prefix(phase);
        }
    }

    /// Write a verbose line above the live bar. `indicatif` redraws the bar
    /// afterwards, so it remains visible at the bottom of the terminal.
    pub fn log_entry(&self, job: &Job, name: impl Display, size: Option<u64>) {
        if job.verbosity() == 0 {
            return;
        }
        let line = if job.verbosity() >= 2 {
            match size {
                Some(n) => format!("{n}\t{name}"),
                None => name.to_string(),
            }
        } else {
            name.to_string()
        };
        match (&self.bar, self.render) {
            // Only a drawn bar needs `println` to redraw around the line.
            (Some(bar), Render::Bar) => bar.println(safe_message(&line)),
            // `ProgressBar::hidden()` swallows `println`, so plain mode writes
            // for itself. Without this, `-v` printed nothing off a terminal.
            _ => {
                let _ = writeln!(io::stderr(), "{line}");
            }
        }
    }

    pub fn reader<R: Read>(&self, reader: R) -> ProgressReader<R> {
        ProgressReader {
            inner: reader,
            bar: self.bar.clone(),
            state: Arc::clone(&self.state),
        }
    }

    pub fn writer<W: Write>(&self, writer: W) -> ProgressWriter<W> {
        ProgressWriter {
            inner: writer,
            bar: self.bar.clone(),
            state: Arc::clone(&self.state),
        }
    }

    fn refresh(&self) {
        refresh(&self.bar, &self.state);
    }
}

fn record_input(bar: &Option<ProgressBar>, state: &Arc<Mutex<CompressionState>>, n: u64) {
    if bar.is_none() {
        return;
    }
    state.lock().expect("progress state poisoned").uncompressed += n;
    refresh(bar, state);
}

fn record_output(bar: &Option<ProgressBar>, state: &Arc<Mutex<CompressionState>>, n: u64) {
    if bar.is_none() {
        return;
    }
    state.lock().expect("progress state poisoned").compressed += n;
    refresh(bar, state);
}

fn set_current(bar: &Option<ProgressBar>, state: &Arc<Mutex<CompressionState>>, current: String) {
    state.lock().expect("progress state poisoned").current = current;
    refresh(bar, state);
}

fn refresh(bar: &Option<ProgressBar>, state: &Arc<Mutex<CompressionState>>) {
    let Some(bar) = bar else {
        return;
    };
    let mut state = state.lock().expect("progress state poisoned");
    if state.render == Render::Sink {
        // Composed under the lock, delivered outside it. A sink is somebody
        // else's code; calling it while holding the state every counter needs
        // turns a slow implementation into a stalled archive, and a curious one
        // that asks the job a question into a deadlock.
        let pending = sink_tick(&mut state);
        drop(state);
        if let Some((sink, event)) = pending {
            sink.on_progress(&event);
        }
        return;
    }
    if state.render == Render::Plain {
        plain_tick(&mut state);
        return;
    }

    // Promote once, the first time the background walk has an answer.
    let promoting = state.total.is_none()
        && state
            .counter
            .as_ref()
            .and_then(|c| c.total())
            .is_some_and(|t| t.0 > 0);
    if promoting && let Some(total) = state.counter.as_ref().and_then(|c| c.total()) {
        state.total = Some(total);
        bar.set_length(total.0);
        bar.set_style(determinate_style());
    }

    // Composing the message costs two `HumanBytes` and a `format!`. At one
    // call per read chunk that dominated the run: forcing the bar on the
    // 391,845-file corpus cost 27% before this throttle and 6% after, which is
    // the background walk alone. The promotion frame is never skipped.
    let now = Instant::now();
    if !promoting
        && let Some(last) = state.last_render
        && now.duration_since(last) < RENDER_INTERVAL
    {
        return;
    }
    state.last_render = Some(now);

    let current =
        (!state.current.is_empty()).then(|| format!("  {}", tail_of(&state.current, MEMBER_WIDTH)));
    let produced = output_summary(state.uncompressed, state.compressed);

    // U3: the frame left in the scrollback should match the receipt. At 100%
    // the `x / x` is redundant with the bar, so the width goes to the totals.
    if state.finishing {
        if let Some((total, _)) = state.total {
            bar.set_position(total);
        }
        // A completed bar is 24 columns saying "100%", which the totals need
        // more than the reader does. The persisted line drops it.
        bar.set_style(summary_style());
        let entries = if state.entries > 0 {
            format!("  {} files", state.entries)
        } else {
            String::new()
        };
        bar.set_message(format!(
            "{}{produced}{entries}",
            HumanBytes(state.uncompressed)
        ));
        return;
    }

    if let Some((total_bytes, total_entries)) = state.total {
        let done = state.uncompressed.min(total_bytes);
        bar.set_position(done);
        let eta = state
            .started
            .and_then(|started| eta(started.elapsed(), done, total_bytes))
            .map(|text| format!("  {text}"))
            .unwrap_or_default();
        let entries = if total_entries > 0 {
            format!("  {} / {} files", state.entries, total_entries)
        } else if state.entries > 0 {
            // Reading an archive knows the byte total but not the member count
            // until the end, so this is a tally rather than a fraction.
            format!("  {} files", state.entries)
        } else {
            String::new()
        };
        // Order is priority order: `{wide_msg}` truncates from the right, so
        // what matters most is written first. Percent and ETA outlive
        // everything (U5); the member name comes next because "which file is
        // it on" is what a stalled-looking run is asking (U3); the counters and
        // the running total go first, and the persisted summary frame carries
        // the totals anyway.
        bar.set_message(format!(
            "{} / {}{eta}{}{entries}{produced}",
            HumanBytes(done),
            HumanBytes(total_bytes),
            current.unwrap_or_default()
        ));
        return;
    }

    // No total yet, so there is no percentage to show. Saying how much has
    // been read is honest; a bare `0.0%` next to U1's real percent-complete is
    // two different numbers wearing the same notation.
    bar.set_message(format!(
        "{} read{produced}{}",
        HumanBytes(state.uncompressed),
        current.unwrap_or_default()
    ));
}

/// How much has been written, and what fraction of the input that is.
///
/// U3: never a bare `(nn.n%)`. A percentage on this line means percent
/// complete and nothing else, so the ratio carries its own units — a reader
/// who sees `75% of input` cannot mistake it for progress.
fn output_summary(read: u64, written: u64) -> String {
    if written == 0 {
        return String::new();
    }
    if read == 0 {
        return format!("  → {}", HumanBytes(written));
    }
    format!(
        "  → {} ({}% of input)",
        HumanBytes(written),
        (written.saturating_mul(100) / read.max(1)).min(999)
    )
}

/// Budget for the member name on the progress line.
///
/// Small on purpose. `{wide_msg}` truncates from the *right*, so a generous
/// budget here just hands indicatif a long string to cut the tail off — which
/// is precisely the end U3 wants kept. Sized so the name still fits after the
/// byte counts on an 80-column terminal, where the whole message budget is
/// about 37 characters.
///
/// A budget computed from the real terminal width would be better on a wide
/// one; that needs width-aware layout, which is U5's remaining work.
const MEMBER_WIDTH: usize = 14;

/// Keep the end of a path when it will not fit.
///
/// Truncating from the right, which is what the terminal would do, leaves the
/// directory prefix and drops the file name — the half that identifies which
/// file this is. This drops the prefix instead.
fn tail_of(name: &str, budget: usize) -> String {
    let count = name.chars().count();
    if count <= budget {
        return name.to_string();
    }
    let tail: String = name
        .chars()
        .skip(count.saturating_sub(budget.saturating_sub(1)))
        .collect();
    format!("…{tail}")
}

/// Build the next event for a [`ProgressSink`], or decide none is due.
///
/// Returns the sink alongside the event so the caller can release the state
/// lock before handing control to it.
fn sink_tick(state: &mut CompressionState) -> Option<(Arc<dyn ProgressSink>, ProgressEvent)> {
    let sink = state.sink.clone()?;
    // Promote the moment the background walk lands, exactly as the bar does;
    // once a total is known it is never withdrawn.
    if state.total.is_none()
        && let Some(total) = state.counter.as_ref().and_then(|counter| counter.total())
        && total.0 > 0
    {
        state.total = Some(total);
    }
    let now = Instant::now();
    if !state.finishing
        && let Some(last) = state.last_sink_emit
        && now.duration_since(last) < SINK_INTERVAL
    {
        return None;
    }
    state.last_sink_emit = Some(now);
    let (bytes_total, entries_total) = match state.total {
        Some((bytes, entries)) => (
            (bytes > 0).then_some(bytes),
            (entries > 0).then_some(entries),
        ),
        None => (None, None),
    };
    let done = match bytes_total {
        Some(total) => state.uncompressed.min(total),
        None => state.uncompressed,
    };
    // Never backwards: a total that arrives after the first samples would
    // otherwise clamp a figure already published.
    let done = done.max(state.emitted_bytes);
    state.emitted_bytes = done;
    let entries_done = state.entries;
    Some((
        sink,
        ProgressEvent {
            phase: state.phase,
            bytes_done: done,
            bytes_total,
            entries_done,
            entries_total,
            compressed_bytes: state.compressed,
            current_path: (!state.current.is_empty()).then(|| state.current.clone()),
        },
    ))
}

/// One sentence per step, for CI logs and screen readers: no redraws, no
/// control characters, and nothing at all until the job has run long enough to
/// be worth narrating.
fn plain_tick(state: &mut CompressionState) {
    let Some(started) = state.started else {
        return;
    };
    let elapsed = started.elapsed();
    if elapsed < Duration::from_secs(2) {
        return;
    }
    let (done, total) = match state.total {
        Some((total, _)) => (state.uncompressed.min(total), Some(total)),
        None => {
            if state.total.is_none()
                && let Some(t) = state.counter.as_ref().and_then(|c| c.total())
                && t.0 > 0
            {
                state.total = Some(t);
            }
            match state.total {
                Some((total, _)) => (state.uncompressed.min(total), Some(total)),
                None => (state.uncompressed, None),
            }
        }
    };
    let decile = total.map_or(0, |t| done.saturating_mul(10) / t.max(1));
    let now = Instant::now();
    // A step is a new decile, or five seconds — whichever arrives later, so a
    // fast job does not narrate every 10% in a burst.
    let due = match state.last_plain {
        None => true,
        Some((last, last_decile)) => {
            now.duration_since(last) >= Duration::from_secs(5) && decile > last_decile
        }
    };
    if !due {
        return;
    }
    state.last_plain = Some((now, decile));
    match total {
        Some(total) => {
            let eta = eta(elapsed, done, total)
                .map(|text| format!("  {text}"))
                .unwrap_or_default();
            let _ = writeln!(
                io::stderr(),
                "xc: {}%  {} / {}{eta}",
                done.saturating_mul(100) / total.max(1),
                HumanBytes(done),
                HumanBytes(total)
            );
        }
        None => {
            let _ = writeln!(
                io::stderr(),
                "xc: {} read, {} written",
                HumanBytes(state.uncompressed),
                HumanBytes(state.compressed)
            );
        }
    }
}

/// Matches the 20 Hz indicatif draws at, so composing a message it will not
/// draw is wasted work.
const RENDER_INTERVAL: Duration = Duration::from_millis(50);

/// The line left in the scrollback: no bar, just what was done.
fn summary_style() -> ProgressStyle {
    ProgressStyle::with_template("{prefix:>12} {wide_msg} | {elapsed_precise}")
        .unwrap_or_else(|_| ProgressStyle::default_bar())
}

fn determinate_style() -> ProgressStyle {
    // A 12-column bar rather than 24. At 80 columns the wider one left a
    // 24-character message budget, which `878.91 KiB / 878.91 KiB` fills on its
    // own — so the member name U3 asks for could never appear. The bar is the
    // first thing to shrink (U5); halving it is barely visible and buys back
    // room for the two things beside it that carry information.
    let template = if colors_enabled() {
        "{prefix:>11} [{bar:12.green/dim}] {percent:>3}% {wide_msg} | {elapsed_precise}"
    } else {
        "{prefix:>11} [{bar:12}] {percent:>3}% {wide_msg} | {elapsed_precise}"
    };
    ProgressStyle::with_template(template)
        .unwrap_or_else(|_| ProgressStyle::default_bar())
        .progress_chars("#>-")
}

/// Time remaining, or `None` while any estimate would be a guess dressed as a
/// fact.
///
/// Three gates, all from U1: at least two seconds of work, at least 5% done,
/// and a rate to divide by. "Stable" is implemented as the average rate over
/// the whole run rather than an instantaneous one — averaging *is* the
/// smoothing, and an instantaneous rate on a tree of small files swings wildly
/// between a big file and a directory.
fn eta(elapsed: Duration, done: u64, total: u64) -> Option<String> {
    if elapsed < Duration::from_secs(2) || done == 0 || total == 0 {
        return None;
    }
    if done * 20 < total {
        return None;
    }
    let rate = done as f64 / elapsed.as_secs_f64();
    if rate <= 0.0 {
        return None;
    }
    let remaining = total.saturating_sub(done) as f64 / rate;
    Some(humanize_eta(remaining))
}

/// Deliberately vague. `00:00:39` claims a precision the estimate does not
/// have; "about 40 s left" says the same thing without the false decimals.
fn humanize_eta(seconds: f64) -> String {
    if seconds < 3.0 {
        return "almost done".to_string();
    }
    if seconds < 90.0 {
        // Round to 5s so the number stops flickering every redraw.
        let rounded = ((seconds / 5.0).round() * 5.0).max(5.0) as u64;
        return format!("about {rounded} s left");
    }
    let minutes = (seconds / 60.0).round() as u64;
    if minutes < 60 {
        format!("about {minutes} min left")
    } else {
        format!("about {} h {} min left", minutes / 60, minutes % 60)
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        // Compose one last frame, bypassing the throttle. Without this the
        // persisted line is whatever was last drawn up to 50 ms before the end
        // — which on a fast job is megabytes stale, and reads as a finished
        // 100% bar beside a byte count that is plainly short of the total.
        if self.bar.is_some() {
            if let Ok(mut state) = self.state.lock() {
                state.last_render = None;
                state.finishing = true;
                if state.render == Render::Sink {
                    state.phase = Phase::Done;
                    // The final frame is a result, not a sample, and the rate
                    // limiter must not be what decides whether a UI ever sees
                    // the job end.
                    state.last_sink_emit = None;
                }
            }
            self.refresh();
        }
        // The job finished; a walk still running is pure cost from here on.
        if let Ok(state) = self.state.lock()
            && let Some(counter) = state.counter.as_ref()
        {
            counter.cancel();
        }
        if let Some(bar) = self.bar.take() {
            // Keep the completed bar in the scrollback. In particular,
            // `finish_and_clear` also clears the lines emitted via `println`,
            // which would make `--verbose` appear to do nothing.
            bar.finish();
            // Move subsequent diagnostics (such as the completion receipt)
            // below the persisted bar — but only when a bar was actually
            // drawn. Plain mode holds a hidden bar, and emitting the separator
            // for it put a stray blank line on stderr for every redirected
            // run, including ones that printed nothing else.
            if self.render == Render::Bar {
                eprintln!();
            }
            // The bar is finished; an interrupt from here on has nothing to
            // draw under and must not resurrect it.
            crate::interrupt::detach_bar();
        }
    }
}

/// A draw target that writes to stderr whether or not stderr is a terminal.
///
/// Only used for an explicit `--progress bar`. The escape sequences are the
/// point — someone who asks for the bar into a pipe is feeding something that
/// understands them, such as `script` or a terminal multiplexer.
#[derive(Debug)]
struct ForcedStderr;

impl indicatif::TermLike for ForcedStderr {
    fn width(&self) -> u16 {
        // No terminal to ask, so assume the conventional default.
        80
    }

    fn move_cursor_up(&self, n: usize) -> io::Result<()> {
        if n > 0 {
            write!(io::stderr(), "\x1b[{n}A")?;
        }
        Ok(())
    }

    fn move_cursor_down(&self, n: usize) -> io::Result<()> {
        if n > 0 {
            write!(io::stderr(), "\x1b[{n}B")?;
        }
        Ok(())
    }

    fn move_cursor_right(&self, n: usize) -> io::Result<()> {
        if n > 0 {
            write!(io::stderr(), "\x1b[{n}C")?;
        }
        Ok(())
    }

    fn move_cursor_left(&self, n: usize) -> io::Result<()> {
        if n > 0 {
            write!(io::stderr(), "\x1b[{n}D")?;
        }
        Ok(())
    }

    fn write_line(&self, s: &str) -> io::Result<()> {
        writeln!(io::stderr(), "{s}")
    }

    fn write_str(&self, s: &str) -> io::Result<()> {
        write!(io::stderr(), "{s}")
    }

    fn clear_line(&self) -> io::Result<()> {
        write!(io::stderr(), "\r\x1b[2K")
    }

    fn flush(&self) -> io::Result<()> {
        io::stderr().flush()
    }
}

/// What the renderer will actually do, once the mode and the terminal are both
/// taken into account.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum Render {
    #[default]
    Off,
    Bar,
    Plain,
    /// Structured events to a [`ProgressSink`]; nothing on stderr.
    Sink,
}

/// `auto` reads the terminal; the explicit modes do not.
///
/// `auto` off a terminal resolves to `plain` rather than silence — that is the
/// case where a redraw would fill a CI log with control characters, and the
/// case where being silent for six seconds looks like a hang. Plain withholds
/// its first line for two seconds, so a job that finishes quickly still prints
/// nothing at all.
fn render_for(mode: ProgressMode) -> Render {
    match mode {
        ProgressMode::Off => Render::Off,
        ProgressMode::Bar => Render::Bar,
        ProgressMode::Plain => Render::Plain,
        ProgressMode::Auto => {
            if io::stderr().is_terminal() && !term_is_dumb() {
                Render::Bar
            } else {
                Render::Plain
            }
        }
    }
}

/// A terminal that cannot be drawn on.
///
/// This has to be checked here, not left to indicatif: its draw target quietly
/// becomes `hidden` on a dumb terminal, so `auto` would resolve to a bar and
/// then render nothing at all. Choosing `plain` instead keeps the promise that
/// `xc` is never silent by accident — which is the case this whole epic
/// started from.
fn term_is_dumb() -> bool {
    match std::env::var_os("TERM") {
        None => true,
        Some(term) => term.is_empty() || term == "dumb",
    }
}

fn colors_enabled() -> bool {
    std::env::var_os("NO_COLOR").is_none()
}

/// A reader that advances a byte progress bar as the encoder consumes input.
pub struct ProgressReader<R> {
    inner: R,
    bar: Option<ProgressBar>,
    state: Arc<Mutex<CompressionState>>,
}

impl<R: Read> Read for ProgressReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let bytes = self.inner.read(buf)?;
        record_input(&self.bar, &self.state, bytes as u64);
        Ok(bytes)
    }
}

/// Counts archive bytes emitted by a compressor while forwarding writes.
pub struct ProgressWriter<W> {
    inner: W,
    bar: Option<ProgressBar>,
    state: Arc<Mutex<CompressionState>>,
}

impl<W> ProgressWriter<W> {
    pub fn into_inner(self) -> W {
        self.inner
    }
}

impl<W: Write> Write for ProgressWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let bytes = self.inner.write(buf)?;
        record_output(&self.bar, &self.state, bytes as u64);
        Ok(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl<W: Seek> Seek for ProgressWriter<W> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.inner.seek(position)
    }
}

#[cfg(test)]
mod tests {
    use super::{CompressionState, Progress, safe_message};

    use indicatif::ProgressBar;
    use std::io::{Read, Write};
    use std::sync::{Arc, Mutex};

    /// The ETA is deliberately withheld until it would be worth trusting.
    /// These are U1's three gates, which exist so `xc` never prints a
    /// confident number it has no basis for.
    #[test]
    fn eta_is_withheld_until_it_means_something() {
        use std::time::Duration;
        // Too early: under two seconds, however much has been done.
        assert!(super::eta(Duration::from_millis(1_999), 500, 1_000).is_none());
        // Long enough, but too little progress to extrapolate from (< 5%).
        assert!(super::eta(Duration::from_secs(10), 4, 100).is_none());
        // Nothing to divide by.
        assert!(super::eta(Duration::from_secs(10), 0, 100).is_none());
        assert!(super::eta(Duration::from_secs(10), 50, 0).is_none());
        // Both gates cleared: half done in ten seconds is ten seconds left.
        assert_eq!(
            super::eta(Duration::from_secs(10), 50, 100).as_deref(),
            Some("about 10 s left")
        );
    }

    /// `00:00:39` claims a precision an extrapolation does not have.
    #[test]
    fn eta_is_phrased_vaguely_on_purpose() {
        assert_eq!(super::humanize_eta(1.0), "almost done");
        // Rounded to 5s so the number does not flicker on every redraw.
        assert_eq!(super::humanize_eta(38.0), "about 40 s left");
        assert_eq!(super::humanize_eta(41.0), "about 40 s left");
        assert_eq!(super::humanize_eta(300.0), "about 5 min left");
        assert_eq!(super::humanize_eta(7_200.0), "about 2 h 0 min left");
        // Never zero: a positive remainder always reads as some time left.
        assert_eq!(super::humanize_eta(4.0), "about 5 s left");
    }

    /// The background walk is what makes the bar determinate, so check it
    /// actually publishes the tree it was given.
    #[test]
    fn background_count_publishes_totals() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("tree");
        std::fs::create_dir(&root).unwrap();
        std::fs::write(root.join("a.bin"), vec![0u8; 1000]).unwrap();
        std::fs::write(root.join("b.bin"), vec![0u8; 2345]).unwrap();
        std::fs::create_dir(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/c.bin"), vec![0u8; 55]).unwrap();

        let counter = super::count_in_background(&[root], false, &[], &[], false);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let total = loop {
            if let Some(total) = counter.total() {
                break total;
            }
            assert!(std::time::Instant::now() < deadline, "count never landed");
            std::thread::sleep(std::time::Duration::from_millis(10));
        };
        // Bytes are file content only; directories contribute entries, not size.
        assert_eq!(total.0, 1000 + 2345 + 55);
        // tree, tree/a.bin, tree/b.bin, tree/sub, tree/sub/c.bin
        assert_eq!(total.1, 5);
    }

    /// A cancelled count must not publish: the job has moved on, and a bar
    /// that promotes after the work is done is worse than one that never did.
    #[test]
    fn a_cancelled_count_publishes_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("tree");
        std::fs::create_dir(&root).unwrap();
        for i in 0..200 {
            std::fs::write(root.join(format!("f{i}")), b"x").unwrap();
        }
        let counter = super::count_in_background(&[root], false, &[], &[], false);
        counter.cancel();
        std::thread::sleep(std::time::Duration::from_millis(200));
        assert!(counter.total().is_none());
    }

    /// U3: a bare percentage on this line means percent complete. The ratio
    /// has to carry its own units so the two can never be confused.
    #[test]
    fn the_ratio_never_renders_as_a_bare_percentage() {
        // Nothing written yet: no ratio at all, rather than `0.0%`.
        assert_eq!(super::output_summary(1000, 0), "");
        // Written but nothing read (raw stdin): a size, still no percentage.
        assert_eq!(super::output_summary(0, 512), "  → 512 B");
        // The ratio is always qualified.
        assert_eq!(super::output_summary(1000, 750), "  → 750 B (75% of input)");
        // Incompressible input does not produce a nonsense figure.
        assert!(super::output_summary(1000, 1100).contains("110% of input"));
        // A pathological ratio is clamped rather than printed in full.
        assert!(super::output_summary(1, 1_000_000).contains("999% of input"));
    }

    /// U3: keep the file name, not the directory prefix, when it will not fit.
    #[test]
    fn long_member_names_keep_their_tail() {
        assert_eq!(super::tail_of("short.txt", 14), "short.txt");
        // Exactly at the budget is left alone.
        assert_eq!(super::tail_of("0123456789abcd", 14), "0123456789abcd");
        // Over it, the *end* survives behind an ellipsis.
        let long = "a-very-long-directory/and-another/file-number-1.bin";
        let cut = super::tail_of(long, 14);
        assert_eq!(cut.chars().count(), 14);
        assert!(cut.starts_with('…'), "{cut}");
        assert!(long.ends_with(cut.trim_start_matches('…')), "{cut}");
        // Multi-byte names are cut on character boundaries, not bytes.
        let unicode = "文書/とても長い名前のファイル.txt";
        let cut = super::tail_of(unicode, 8);
        assert_eq!(cut.chars().count(), 8);
        assert!(unicode.ends_with(cut.trim_start_matches('…')));
    }

    /// The total is the number the bar divides by, so it has to mean the same
    /// thing as the bytes the writer will report reading: a hard link's data
    /// is stored once, however many names point at it (U1/U3).
    #[cfg(unix)]
    #[test]
    fn the_counter_charges_shared_data_once() {
        use std::fs;
        let dir = tempfile::tempdir().unwrap();
        let tree = dir.path().join("tree");
        fs::create_dir(&tree).unwrap();
        fs::write(tree.join("a.bin"), vec![7u8; 4096]).unwrap();
        fs::hard_link(tree.join("a.bin"), tree.join("b.bin")).unwrap();
        fs::hard_link(tree.join("a.bin"), tree.join("c.bin")).unwrap();
        // An unshared file too, so the total is not merely "one file".
        fs::write(tree.join("d.bin"), vec![9u8; 1024]).unwrap();
        // A symlink is not a file and carries no data of its own; it was
        // already counted as zero bytes and still is.
        std::os::unix::fs::symlink("a.bin", tree.join("link")).unwrap();

        let (bytes, entries) = counted(&[tree], false);
        assert_eq!(
            bytes,
            4096 + 1024,
            "hard-linked data counted more than once"
        );
        // The link names are still members: four files, a symlink, the dir.
        assert_eq!(entries, 6);
    }

    /// `--dereference` writes every name in full, so every name is charged.
    #[cfg(unix)]
    #[test]
    fn dereference_charges_every_name() {
        use std::fs;
        let dir = tempfile::tempdir().unwrap();
        let tree = dir.path().join("tree");
        fs::create_dir(&tree).unwrap();
        fs::write(tree.join("a.bin"), vec![7u8; 4096]).unwrap();
        fs::hard_link(tree.join("a.bin"), tree.join("b.bin")).unwrap();

        let (bytes, entries) = counted(&[tree], true);
        assert_eq!(bytes, 4096 * 2);
        assert_eq!(entries, 3);
    }

    /// Run the background counter to completion and report what it published.
    #[cfg(unix)]
    fn counted(sources: &[std::path::PathBuf], dereference: bool) -> (u64, u64) {
        use std::time::{Duration, Instant};
        let counter = super::count_in_background(sources, dereference, &[], &[], true);
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            if let Some(total) = counter.total() {
                return total;
            }
            assert!(Instant::now() < deadline, "the counter published no total");
            std::thread::yield_now();
        }
    }

    #[test]
    fn progress_messages_cannot_escape_their_line() {
        assert_eq!(safe_message("good\nbad\r\t\u{1b}"), "good␊bad␍⇥�");
    }

    #[test]
    fn progress_tracks_input_and_archive_bytes() {
        let bar = ProgressBar::hidden();
        let progress = Progress {
            bar: Some(bar.clone()),
            state: Arc::new(Mutex::new(CompressionState::default())),
            render: super::Render::Bar,
        };
        let mut reader = progress.reader(&b"archive"[..]);
        let mut output = Vec::new();
        reader.read_to_end(&mut output).unwrap();
        let mut writer = progress.writer(Vec::new());
        writer.write_all(b"zip").unwrap();
        assert_eq!(output, b"archive");
        let state = progress.state.lock().unwrap();
        assert_eq!(state.uncompressed, 7);
        assert_eq!(state.compressed, 3);
    }
}
