//! The API a graphical front end links.
//!
//! This module is xc's answer to a question the command line never has to ask:
//! *what does an application need that a terminal does not?* Five things, and
//! this module is those five things.
//!
//! 1. **Structured progress.** A terminal wants a line; a window wants numbers.
//!    [`ProgressSink`] receives [`ProgressEvent`]s at about 4 Hz plus one on
//!    every phase change and one at the end, fed by the same counters and the
//!    same background walk that draw the CLI's bar — there is no second
//!    accounting path to drift.
//! 2. **Per-job cancellation.** The CLI stops on a process-wide flag, which is
//!    the only signal a one-job process has. Every engine call takes a
//!    [`CancelToken`] instead, so a host running several jobs can stop one of
//!    them.
//! 3. **Passwords that stay in memory.** [`crate::password::Source::Memory`],
//!    so a GUI never has to write a password to a file to hand it to xc.
//! 4. **Classified failures.** [`EngineError`] says *what kind* of failure,
//!    keeping xc's own wording for display. A host can prompt for a password,
//!    or offer to locate a missing volume part, because it can tell those two
//!    apart without parsing prose.
//! 5. **Answers before the job.** [`capabilities`] describes what each format
//!    can do, [`estimate`] predicts size and time inside a time budget, and
//!    [`volume_plan`] says what a split would produce — all without touching
//!    the destination.
//!
//! Everything else in the crate is the CLI's machinery. It is `pub` because the
//! binary is a separate crate, not because it is a supported API; build against
//! `engine` and it will keep working.
//!
//! Concurrency: one job at a time, for now. `src/engine/README.md` audits the
//! process-global state that makes that necessary and says what each piece
//! would need before the limit can be lifted.
//!
//! # Calling `create` with a sink
//!
//! ```no_run
//! use std::path::PathBuf;
//! use std::sync::Arc;
//! use std::sync::atomic::{AtomicU64, Ordering};
//! use xc::engine::{self, CancelToken, CreateRequest, Phase, ProgressEvent, ProgressSink};
//!
//! /// A sink is called from the working thread, so it must not block and must
//! /// not call back into the job. Storing numbers for the UI thread to read is
//! /// the shape that always works.
//! struct Percent {
//!     done: AtomicU64,
//! }
//!
//! impl ProgressSink for Percent {
//!     fn on_progress(&self, event: &ProgressEvent) {
//!         if let Some(total) = event.bytes_total {
//!             self.done
//!                 .store(event.bytes_done * 100 / total.max(1), Ordering::Relaxed);
//!         }
//!         if event.phase == Phase::Done {
//!             println!("finished {} entries", event.entries_done);
//!         }
//!     }
//! }
//!
//! let request = CreateRequest::new(
//!     vec![PathBuf::from("/home/me/photos")],
//!     PathBuf::from("/home/me/photos.tar.zst"),
//! );
//!
//! let cancel = CancelToken::new();
//! // Hand a clone to whatever draws the Cancel button; `cancel.cancel()` stops
//! // the job at its next check point and removes the partial archive.
//! let button = cancel.clone();
//!
//! let sink = Arc::new(Percent { done: AtomicU64::new(0) });
//! let report = engine::create(&request, sink, cancel)?;
//! println!("{} entries -> {} bytes", report.entries, report.archive_bytes);
//! # let _ = button;
//! # Ok::<(), engine::EngineError>(())
//! ```

mod capabilities;
mod entry;
mod error;
mod estimate;
mod volume;

pub use capabilities::{
    CAPABILITIES_SCHEMA_VERSION, Capabilities, FormatCapability, FormatId, LevelRange,
    ProfileLevels, capabilities,
};
pub use entry::Entry;
pub use error::EngineError;
pub use estimate::Estimate;
pub use volume::volume_plan;

pub use crate::archive::InfoReport;
pub use crate::cli::LinksPolicy;
pub use crate::interrupt::CancelToken;
pub use crate::password::{Secret, Source as PasswordSource};
pub use crate::plan::{ConflictPolicy, MetadataPolicy};
pub use crate::profile::Profile;
pub use crate::progress::{Phase, ProgressEvent, ProgressSink};

use crate::archive::CancelScope;
use crate::cli::ProgressMode;
use crate::format::{Codec, Container};
use crate::plan::Job;
use crate::progress::SinkHandle;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// A stateless handle, for hosts that prefer a receiver to a free function.
///
/// There is nothing in it. xc's engine holds no cache, no thread pool and no
/// configuration; every call is described entirely by its arguments. The type
/// exists so a host's dependency-injection layer has something to hold.
#[derive(Debug, Clone, Copy, Default)]
pub struct Engine;

impl Engine {
    pub fn new() -> Self {
        Self
    }

    pub fn capabilities(&self) -> Capabilities {
        capabilities()
    }

    pub fn create(
        &self,
        request: &CreateRequest,
        sink: Arc<dyn ProgressSink>,
        cancel: CancelToken,
    ) -> Result<CreateReport, EngineError> {
        create(request, sink, cancel)
    }

    pub fn extract(
        &self,
        request: &ExtractRequest,
        sink: Arc<dyn ProgressSink>,
        cancel: CancelToken,
    ) -> Result<ExtractReport, EngineError> {
        extract(request, sink, cancel)
    }

    pub fn test(
        &self,
        archive: &Path,
        password: Option<&Secret>,
        sink: Arc<dyn ProgressSink>,
        cancel: CancelToken,
    ) -> Result<TestReport, EngineError> {
        test(archive, password, sink, cancel)
    }

    pub fn info(
        &self,
        archive: &Path,
        password: Option<&Secret>,
    ) -> Result<InfoReport, EngineError> {
        info(archive, password)
    }

    pub fn list(
        &self,
        archive: &Path,
        password: Option<&Secret>,
    ) -> Result<Vec<Entry>, EngineError> {
        list(archive, password)
    }

    pub fn estimate(
        &self,
        request: &CreateRequest,
        budget: Duration,
    ) -> Result<Estimate, EngineError> {
        estimate(request, budget)
    }
}

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

/// Everything needed to create one archive.
///
/// Built with [`CreateRequest::new`] and then adjusted field by field: the
/// struct is plain data on purpose, because a host's own settings store is
/// going to fill it in.
///
/// Paths should be absolute. The engine never changes the process's working
/// directory — `-C` exists for the command line, and a `chdir` in a process
/// with a UI thread is a bug waiting for a second job.
#[derive(Debug, Clone)]
pub struct CreateRequest {
    pub sources: Vec<PathBuf>,
    /// Where to write. Its suffix decides the format unless `format` says
    /// otherwise.
    pub dest: PathBuf,
    pub format: Option<FormatId>,
    /// The goal, when `level` and `threads` are not given explicitly. Also
    /// decides the format when neither `format` nor `dest`'s suffix does.
    pub profile: Profile,
    pub level: Option<i32>,
    /// Codec worker threads; `Some(0)` means one per core. Reading and framing
    /// sources is single-threaded whatever this says.
    pub threads: Option<u32>,
    /// zstd long-distance matching window, as a power of two.
    pub long: Option<u32>,
    /// Allow zstd levels 20–22, which cost memory out of proportion.
    pub ultra: bool,
    /// xz `-e`.
    pub extreme: bool,
    /// Glob patterns to leave out.
    pub exclude: Vec<String>,
    /// Keep OS junk (`.DS_Store`, `Thumbs.db`, …). Off by default, as `xc pack`
    /// is.
    pub include_junk: bool,
    /// Collect extended attributes and ACLs from the sources.
    pub store_xattrs: bool,
    /// Follow symlinks and archive what they point at.
    pub dereference: bool,
    /// What to do about links the container cannot represent.
    pub links: LinksPolicy,
    /// Delete the sources once the archive is written.
    pub remove_sources: bool,
    /// Overwrite an existing destination.
    pub force: bool,
    /// Split the finished archive into `NAME.001…` parts of this size.
    pub volume_size: Option<u64>,
    /// 7z only. Held in memory and never written anywhere.
    pub password: Option<Arc<Secret>>,
    /// I/O buffer, in bytes. `None` is xc's own default, the same one the
    /// command line resolves for `--buf-size`.
    pub buf_size: Option<usize>,
    /// Uncompressed bytes per `.xz` block, when the format is xz and more than
    /// one thread is asked for. `None` uses the level's default. This is the
    /// per-job form of `XC_XZ_BLOCK_SIZE`, which is process-wide and therefore
    /// no use to a host running jobs on its own threads.
    pub xz_block_size: Option<u64>,
}

impl CreateRequest {
    /// A request with xc's own defaults: balanced profile, format from the
    /// destination suffix, junk filtered, links refused rather than silently
    /// dropped.
    pub fn new(sources: Vec<PathBuf>, dest: PathBuf) -> Self {
        Self {
            sources,
            dest,
            format: None,
            profile: Profile::default(),
            level: None,
            threads: None,
            long: None,
            ultra: false,
            extreme: false,
            exclude: Vec::new(),
            include_junk: false,
            store_xattrs: false,
            dereference: false,
            links: LinksPolicy::Fail,
            remove_sources: false,
            force: false,
            volume_size: None,
            password: None,
            buf_size: None,
            xz_block_size: None,
        }
    }

    /// Work out the format, level and thread count this request means, without
    /// touching the filesystem.
    ///
    /// The versioned profile contract in [`crate::profile`] does the deciding,
    /// so a request that names a profile and nothing else gets exactly the
    /// settings `xc pack --profile` would.
    fn resolve(&self) -> Result<Resolved, EngineError> {
        let id = self
            .format
            .or_else(|| FormatId::from_path(&self.dest))
            .unwrap_or(match self.profile {
                Profile::Portable => FormatId::TarGzip,
                _ => FormatId::TarZstd,
            });
        let Some((container, codec)) = id.container_codec() else {
            return Err(EngineError::usage(format!(
                "xc cannot write '{}' archives",
                id.as_str()
            )));
        };
        if id.as_archive_format().is_none() || codec == Codec::Lz4 {
            return Err(EngineError::usage(format!(
                "'{}' is a read-only format; xc writes tar, tar.zst, tar.gz, tar.xz, \
                 tar.bz2, zip and 7z",
                id.as_str()
            )));
        }
        // The profile layer names formats by the same suffixes. Every writable
        // row resolves; the read-only ones were refused just above, so a
        // failure here would be a bug rather than a bad request.
        let profile_format = crate::profile::Format::from_suffix(id.as_str()).ok_or_else(|| {
            EngineError::usage(format!("unknown output format '{}'", id.as_str()))
        })?;
        let resolved = crate::profile::resolve(crate::profile::ResolveRequest {
            profile: self.profile,
            format: Some(profile_format),
            output_suffix: None,
            level: self.level,
            threads: self.threads,
        })
        .map_err(|error| EngineError::usage(error.to_string()))?;
        Ok(Resolved {
            id,
            container,
            codec,
            // A container with no *stream* codec still has a level: 7z's LZMA2
            // preset and ZIP's deflate level both come off `Job::level`. The
            // profile layer reports `None` for them, because it models the
            // stream codecs; leaving that as xc's bare default would mean
            // `Profile::Small` silently produced a level-3 7z. The container
            // formats therefore take the profile's own non-zstd numbers, which
            // are the ones `capabilities()` publishes for them.
            level: resolved
                .level()
                .or(self.level)
                .unwrap_or_else(|| container_profile_level(self.profile)),
            threads: crate::plan::resolve_threads(resolved.threads()),
            threads_requested: resolved.threads(),
        })
    }
}

/// The level a profile means for a container that compresses per member (7z,
/// ZIP) rather than through a stream codec. These are `profile.rs`'s own
/// non-zstd numbers; `tests/engine.rs` pins them against the table.
fn container_profile_level(profile: Profile) -> i32 {
    match profile {
        Profile::Fast => 1,
        Profile::Balanced | Profile::Portable => 6,
        Profile::Small => 9,
    }
}

#[derive(Debug)]
struct Resolved {
    id: FormatId,
    container: Container,
    codec: Codec,
    level: i32,
    threads: u32,
    threads_requested: u32,
}

/// Everything needed to restore one archive.
#[derive(Debug, Clone)]
pub struct ExtractRequest {
    pub archive: PathBuf,
    pub dest_dir: PathBuf,
    pub conflict: ConflictPolicy,
    /// Members or globs to restore. Empty means everything.
    pub only: Vec<String>,
    /// Leading path components to drop from every member.
    pub strip_components: u32,
    /// Drop OS junk members instead of restoring them.
    pub no_junk: bool,
    /// Write straight into the destination instead of staging first. Faster,
    /// and gives up the all-or-nothing guarantee — a failure leaves a partial
    /// tree. The engine's default is `false` for that reason.
    pub in_place: bool,
    pub metadata: MetadataPolicy,
    pub password: Option<Arc<Secret>>,
    /// Refuse before writing anything when the destination volume has fewer
    /// than this many bytes free.
    ///
    /// The engine does not compute it: knowing the unpacked size means reading
    /// the whole archive, which is [`info`]'s job and the host's decision to
    /// pay for. Set it from `InfoReport::logical_size` when the host has asked.
    pub expected_bytes: Option<u64>,
}

impl ExtractRequest {
    /// A request with xc's own defaults: keep existing files, restore
    /// everything, stage the write so a failure leaves nothing behind.
    pub fn new(archive: PathBuf, dest_dir: PathBuf) -> Self {
        Self {
            archive,
            dest_dir,
            conflict: ConflictPolicy::KeepExisting,
            only: Vec::new(),
            strip_components: 0,
            no_junk: false,
            in_place: false,
            metadata: MetadataPolicy::default(),
            password: None,
            expected_bytes: None,
        }
    }
}

// ---------------------------------------------------------------------------
// Reports
// ---------------------------------------------------------------------------

/// What a finished create produced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CreateReport {
    /// The archive that was written. When `parts` is non-empty this file no
    /// longer exists: the split deletes it once every part is on disk.
    pub archive: PathBuf,
    /// The `NAME.001…` set, when volumes were asked for.
    pub parts: Vec<PathBuf>,
    /// Logical bytes read from the sources. A hard link's data is counted once,
    /// because it is stored once.
    pub input_bytes: u64,
    /// Bytes the archive occupies.
    pub archive_bytes: u64,
    pub entries: u64,
    /// Members left out because they could not be read. Zero on a clean run.
    pub skipped: u32,
    pub duration: Duration,
}

impl CreateReport {
    /// Archive bytes over input bytes. `None` when there was no input to
    /// compare against.
    pub fn ratio(&self) -> Option<f64> {
        (self.input_bytes > 0).then(|| self.archive_bytes as f64 / self.input_bytes as f64)
    }
}

/// What a finished extract produced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ExtractReport {
    pub dest: PathBuf,
    /// Members restored.
    pub entries: u64,
    /// Logical bytes written.
    pub bytes: u64,
    /// Members left in place because they already existed.
    pub kept: u64,
    /// Every member the archive held, when the reader counted them. Zero means
    /// the container did not report it, and a UI should show the restored count
    /// alone rather than invent a denominator.
    pub total: u64,
    pub duration: Duration,
}

/// What a finished test found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct TestReport {
    pub archive: PathBuf,
    /// Members read back and checked.
    pub entries: u64,
    /// Logical bytes verified.
    pub bytes: u64,
    pub duration: Duration,
}

// ---------------------------------------------------------------------------
// Operations
// ---------------------------------------------------------------------------

/// Create an archive.
///
/// `sink` receives progress; `cancel` stops the job. Cancelling removes the
/// partial archive and returns [`EngineError::Cancelled`] — the destination is
/// never left half-written, because the archive is built in a temporary beside
/// it and renamed into place only on success.
pub fn create(
    request: &CreateRequest,
    sink: Arc<dyn ProgressSink>,
    cancel: CancelToken,
) -> Result<CreateReport, EngineError> {
    let resolved = request.resolve()?;
    let mut job = Job::create(
        request.sources.clone(),
        request.dest.clone(),
        resolved.id.as_archive_format(),
    )?;
    job.container = resolved.container;
    job.codec = resolved.codec;
    job.level = resolved.level;
    job.threads = resolved.threads;
    job.threads_requested = resolved.threads_requested;
    job.long = request.long;
    job.ultra = request.ultra;
    job.extreme = request.extreme;
    job.exclude = request.exclude.clone();
    job.include_junk = request.include_junk;
    job.store_xattrs = request.store_xattrs;
    job.dereference = request.dereference;
    job.links = request.links;
    job.remove = request.remove_sources;
    job.force = request.force;
    job.volume_size = request.volume_size;
    if let Some(buf_size) = request.buf_size {
        job.buf_size = buf_size.max(4096);
    }
    job.xz_block_size = request.xz_block_size.filter(|size| *size > 0);
    if let Some(password) = &request.password {
        job.set_password(crate::password::Source::Memory(Arc::clone(password)))?;
    }
    // `--remove` prompts on the command line when `--force` is absent. A prompt
    // has no meaning here: nobody is reading this process's stdin. Asking is the
    // host's job, and by the time it passes `remove_sources` it has asked.
    if job.remove {
        job.force = true;
    }
    run_job(&job, sink, cancel, |job| {
        let started = Instant::now();
        let (outcome, _phases, io_summary, output) = crate::archive::create(job)?;
        let input = io_summary.unwrap_or_default();
        let archive_bytes = std::fs::metadata(&request.dest)
            .map(|meta| meta.len())
            .unwrap_or(output.bytes);
        let parts = match request.volume_size {
            // After a split the archive itself is gone, so its size comes from
            // what the writer counted rather than from the filesystem.
            Some(size) => volume_plan(archive_bytes.max(output.bytes), size, &request.dest)
                .into_iter()
                .map(|(path, _)| path)
                .collect(),
            None => Vec::new(),
        };
        Ok(CreateReport {
            archive: request.dest.clone(),
            parts,
            input_bytes: input.logical_bytes,
            archive_bytes,
            entries: input.counts.total,
            skipped: match outcome {
                crate::archive::Outcome::Success => 0,
                crate::archive::Outcome::Partial { skipped } => skipped,
            },
            duration: started.elapsed(),
        })
    })
}

/// Restore an archive.
///
/// Cancelling rolls the staged output back: nothing the job wrote survives,
/// unless [`ExtractRequest::in_place`] was set, which is what asking for
/// `in_place` means.
pub fn extract(
    request: &ExtractRequest,
    sink: Arc<dyn ProgressSink>,
    cancel: CancelToken,
) -> Result<ExtractReport, EngineError> {
    if let Some(needed) = request.expected_bytes
        && let Some(free) = free_space(&request.dest_dir)
        && free < needed
    {
        return Err(EngineError::InsufficientSpace { needed, free });
    }
    let mut job = Job::extract(request.archive.clone(), request.dest_dir.clone())?;
    job.conflict_policy = request.conflict;
    job.strip_components = request.strip_components;
    job.no_junk = request.no_junk;
    job.in_place = request.in_place;
    job.metadata = request.metadata;
    job.selection =
        crate::selection::Selection::from_cli(&request.only, &[], &[], false, &[], &[], false)?;
    if let Some(password) = &request.password {
        job.password_source = Some(crate::password::Source::Memory(Arc::clone(password)));
    }
    run_job(&job, sink, cancel, |job| {
        let started = Instant::now();
        let mut summary = crate::archive::ReadSummary::default();
        crate::archive::extract_measured(job, &mut summary)?;
        Ok(ExtractReport {
            dest: request.dest_dir.clone(),
            entries: summary.entries,
            bytes: summary.logical_bytes,
            kept: summary.kept,
            total: summary.total,
            duration: started.elapsed(),
        })
    })
}

/// Read an archive back and check it, writing nothing.
pub fn test(
    archive: &Path,
    password: Option<&Secret>,
    sink: Arc<dyn ProgressSink>,
    cancel: CancelToken,
) -> Result<TestReport, EngineError> {
    let mut job = Job::test(archive.to_path_buf())?;
    if let Some(secret) = password {
        job.password_source = Some(crate::password::Source::Memory(Arc::new(
            secret.duplicate(),
        )));
    }
    run_job(&job, sink, cancel, |job| {
        let started = Instant::now();
        let mut summary = crate::archive::ReadSummary::default();
        crate::archive::test_archive_measured(job, &mut summary)?;
        Ok(TestReport {
            archive: archive.to_path_buf(),
            entries: summary.entries,
            bytes: summary.logical_bytes,
            duration: started.elapsed(),
        })
    })
}

/// Summarize an archive: format, member counts, sizes, date range.
///
/// No sink and no cancel token, deliberately. This is the call a UI makes to
/// fill in "412 MB packed → 1.4 GB on disk" before an extract dialog opens, and
/// it either answers quickly or the archive is a streaming format that has to
/// be decompressed to be counted — in which case a host should run it on a
/// worker and show a spinner rather than pretend it has a percentage.
pub fn info(archive: &Path, password: Option<&Secret>) -> Result<InfoReport, EngineError> {
    crate::archive::info_report(archive, None, password, ProgressMode::Off)
        .map_err(EngineError::from)
}

/// List an archive's members as structured rows. See [`Entry`].
pub fn list(archive: &Path, password: Option<&Secret>) -> Result<Vec<Entry>, EngineError> {
    entry::list(archive, password)
}

/// Predict the size and duration of a create, inside a time budget.
///
/// See [`Estimate`] for what the numbers mean and how far to trust them.
pub fn estimate(request: &CreateRequest, budget: Duration) -> Result<Estimate, EngineError> {
    estimate::estimate(request, budget)
}

/// Free bytes on the volume holding `path`, or its nearest existing ancestor.
///
/// `None` when the platform has no answer here yet — Windows needs
/// `GetDiskFreeSpaceEx`, which belongs to the Windows-port lane. A host that
/// gets `None` should skip its free-space guard rather than block the action.
pub fn free_space(path: &Path) -> Option<u64> {
    // The destination directory often does not exist yet ("extract into a new
    // folder"), and `statvfs` needs a path that does. Walking up finds the
    // volume, which is the thing actually being asked about.
    let mut probe = path;
    loop {
        if probe.exists() {
            return available_space(probe);
        }
        probe = probe.parent()?;
    }
}

#[cfg(unix)]
fn available_space(path: &Path) -> Option<u64> {
    use std::ffi::CString;
    use std::mem::MaybeUninit;
    use std::os::unix::ffi::OsStrExt;

    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut values = MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `path` is NUL-terminated and `values` points at writable storage.
    if unsafe { libc::statvfs(path.as_ptr(), values.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: statvfs returned success, so the structure is initialized.
    let values = unsafe { values.assume_init() };
    // `f_bavail` is 32-bit on macOS and 64-bit on Linux; the conversion is
    // required on one and redundant on the other, and there is no spelling that
    // is warning-free on both.
    #[allow(clippy::useless_conversion)]
    Some(u64::from(values.f_bavail).saturating_mul(values.f_frsize))
}

#[cfg(windows)]
fn available_space(path: &Path) -> Option<u64> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

    // Wide, NUL-terminated. `\\?\`-prefixed paths are accepted as they are.
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut available: u64 = 0;
    // SAFETY: `wide` is NUL-terminated; `available` is writable; the two
    // pointers the call may leave null are documented as optional.
    let ok = unsafe {
        GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut available,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        )
    };
    (ok != 0).then_some(available)
}

#[cfg(not(any(unix, windows)))]
fn available_space(_path: &Path) -> Option<u64> {
    None
}

/// The shared prologue and epilogue of every job the engine runs.
///
/// Four things happen here and nowhere else, which is why every operation goes
/// through it:
///
/// * the process is marked as embedded, so a Ctrl-C cancels the running jobs
///   instead of calling `exit` under the host's window;
/// * the job's cancel token is bound to this thread, which is what makes every
///   `was_interrupted` check in the writers and readers a *per-job* check;
/// * progress is routed to the sink and the terminal renderer is switched off,
///   so two displays never compete for stderr;
/// * an already-cancelled token is honoured before any work starts.
fn run_job<T>(
    job: &Job,
    sink: Arc<dyn ProgressSink>,
    cancel: CancelToken,
    run: impl FnOnce(&Job) -> Result<T, crate::error::Error>,
) -> Result<T, EngineError> {
    crate::archive::set_embedded();
    let mut job = job.clone();
    job.cancel = cancel.clone();
    job.progress_sink = SinkHandle::new(sink);
    job.progress = ProgressMode::Off;
    // `-q` on the job: the CLI's receipts, warnings and prompts all go to
    // stderr, which in a windowed application goes nowhere useful.
    job.quiet = true;
    let _scope = CancelScope::enter(&cancel);
    if cancel.is_cancelled() {
        return Err(EngineError::Cancelled);
    }
    match run(&job) {
        Ok(value) => Ok(value),
        // A job that failed *because* it was cancelled reports the
        // cancellation, whatever the underlying error happened to be: a
        // half-written temporary that could not be flushed is the
        // cancellation's aftermath, not a second diagnosis. This is `main`'s
        // own rule for the interrupt flag, applied per job.
        Err(_) if cancel.is_cancelled() => Err(EngineError::Cancelled),
        Err(error) => Err(EngineError::from(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every profile level `capabilities()` advertises is the level a request
    /// naming that profile actually resolves to. The table would otherwise be a
    /// second, unenforced claim about the same numbers.
    #[test]
    fn the_advertised_profile_levels_are_the_ones_requests_resolve_to() {
        for row in capabilities().formats.iter() {
            let Some(levels) = row.profile_levels else {
                continue;
            };
            for (profile, expected) in [
                (Profile::Fast, levels.fast),
                (Profile::Balanced, levels.balanced),
                (Profile::Small, levels.small),
                (Profile::Portable, levels.portable),
            ] {
                let mut request = CreateRequest::new(
                    vec![PathBuf::from("/tmp/src")],
                    PathBuf::from(format!("/tmp/out.{}", row.extensions[0])),
                );
                request.profile = profile;
                let resolved = request
                    .resolve()
                    .unwrap_or_else(|error| panic!("{} / {profile}: {error}", row.id.as_str()));
                assert_eq!(
                    resolved.level,
                    expected,
                    "{} at profile {profile}",
                    row.id.as_str()
                );
            }
        }
    }

    /// A read-only format is refused before anything opens a file.
    #[test]
    fn a_read_only_format_cannot_be_a_create_target() {
        for id in [
            FormatId::Rar,
            FormatId::Lz4,
            FormatId::TarLz4,
            FormatId::Iso,
        ] {
            let mut request =
                CreateRequest::new(vec![PathBuf::from("/tmp/src")], PathBuf::from("/tmp/out"));
            request.format = Some(id);
            let error = request.resolve().unwrap_err();
            assert_eq!(error.kind(), "usage", "{} gave {error:?}", id.as_str());
        }
    }

    /// With no format and no informative suffix, the profile decides -- and
    /// `portable` is the one that means tar.gz.
    #[test]
    fn the_profile_picks_the_format_when_nothing_else_does() {
        let mut request = CreateRequest::new(
            vec![PathBuf::from("/tmp/src")],
            PathBuf::from("/tmp/archive"),
        );
        assert_eq!(request.resolve().unwrap().id, FormatId::TarZstd);
        request.profile = Profile::Portable;
        assert_eq!(request.resolve().unwrap().id, FormatId::TarGzip);
    }
}
