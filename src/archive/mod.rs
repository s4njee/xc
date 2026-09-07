use crate::error::Error;
use crate::format::{Codec, Container};
use crate::plan::{Job, Kind, Sink};
use crate::source::EntryCounts;
use crate::stats::Phases;
use std::fs::{self, File};
use std::io::{self, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, Once};
use std::time::Instant;

mod attrs;
mod cat;
mod extract;
mod info;
pub(crate) mod open;
#[cfg(feature = "rar")]
mod rar;
pub(crate) mod sanitize;
mod sevenz_pool;
mod sevenzip;
mod smart;
mod tar;
pub(crate) mod volume;
mod zip;

/// What `xc` says about a RAR it will not read.
///
/// Reached when the `rar` feature is off — a packager who cannot ship the
/// non-free unrar sources still gets a build that *recognizes* the format and
/// says so, rather than calling a plainly-RAR file unrecognized.
#[cfg(not(feature = "rar"))]
pub(crate) fn rar_unreadable(path: &std::path::Path) -> Error {
    // Only the path is untrusted, so only the path is sanitized; `Error::corrupt`
    // would otherwise escape this message's own newlines along with it.
    let name = crate::error::safe_message(&path.display().to_string());
    let quoted = crate::shell::quote(path);
    // Exit 4, the same code the "unrecognized archive format" message it
    // replaces uses, because callers already branch on that.
    Error::Corrupt(format!(
        "{name}: this is a RAR archive, which this build cannot read\n  \
         built without the `rar` feature, which vendors RARLAB's unrar\n  \
         try: `unar {quoted}`, or `7z x {quoted}`"
    ))
}

/// `xc` does not read optical disc images, and says which format it is rather
/// than calling it unrecognized.
///
/// Detected by name, not content: an ISO 9660 volume descriptor lives at byte
/// 32769, and the format sniffer reads 512 bytes. Making every archive open
/// probe 32 KB to improve one error message is not a trade worth taking.
pub(crate) fn iso_unreadable(path: &std::path::Path) -> Error {
    let name = crate::error::safe_message(&path.display().to_string());
    let quoted = crate::shell::quote(path);
    Error::Corrupt(format!(
        "{name}: this looks like an ISO disc image, which xc cannot read\n  \
         xc archives files; reading a filesystem image is a different job\n  \
         try: `7z x {quoted}`, or mount it"
    ))
}

/// Refusing to create a RAR is not conditional on being able to read one: the
/// compression algorithm is proprietary and no implementation may exist, so
/// this is the answer with or without the `rar` feature.
pub(crate) fn rar_creation_refused() -> Error {
    Error::usage(
        "RAR archives cannot be created: the compression algorithm is proprietary\n  \
         xc reads RAR but writes tar, tar.zst, tar.gz, tar.xz, tar.bz2, zip and 7z",
    )
}

pub use cat::cat;
/// Used by `engine::entry` to skip the pax headers a listing must not show.
pub(crate) use extract::is_tar_metadata;
pub use extract::{extract, extract_measured, list, test_archive, test_archive_measured};
pub use info::{ExtractPreview, preview_extract, render_preview_block};
pub use info::{InfoReport, report as info_report};
pub use info::{list_format, member_names, run as info};
/// Used by `engine::entry`, which opens a 7z for itself so it can read the
/// fields the CLI listing does not carry.
pub(crate) use sevenzip::sz_password;
pub use smart::single_top_dir;

/// Seekable discard sink used by benchmarks. `bytes` is the final logical
/// output length, while the CRC covers the write stream (including rewrites
/// performed by seek-based containers such as 7z).
pub struct NullSink {
    len: u64,
    pos: u64,
    checksum: crc32fast::Hasher,
}

/// Count bytes sent to a real streaming destination without writing any
/// diagnostics into that byte stream.
pub(crate) struct CountingWriter<W> {
    pub(crate) inner: W,
    pub(crate) bytes: u64,
}

impl<W> CountingWriter<W> {
    pub(crate) fn new(inner: W) -> Self {
        Self { inner, bytes: 0 }
    }
}

impl<W: Write> Write for CountingWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let written = self.inner.write(buf)?;
        self.bytes += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl Default for NullSink {
    fn default() -> Self {
        Self {
            len: 0,
            pos: 0,
            checksum: crc32fast::Hasher::new(),
        }
    }
}

impl NullSink {
    pub fn finish(self) -> OutputSummary {
        OutputSummary {
            bytes: self.len,
            checksum_crc32: Some(self.checksum.finalize()),
        }
    }
}

impl Write for NullSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = buf.len();
        self.checksum.update(buf);
        self.pos += n as u64;
        self.len = self.len.max(self.pos);
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl io::Seek for NullSink {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        let new_pos: i64 = match pos {
            io::SeekFrom::Start(o) => o as i64,
            io::SeekFrom::End(o) => self.len as i64 + o,
            io::SeekFrom::Current(o) => self.pos as i64 + o,
        };
        if new_pos < 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "seek before start",
            ));
        }
        self.pos = new_pos as u64;
        Ok(self.pos)
    }
}

#[derive(Debug)]
pub enum Outcome {
    Success,
    Partial { skipped: u32 },
}

/// What a read pass saw, for the receipt at the end of the run.
///
/// U4 wants the closing line to name entries and logical bytes, and the only
/// place that knows both is the pass that just walked the archive. `entries ==
/// 0` means "nobody counted" — the compatibility formats do not fill this in,
/// so the receipt falls back to its terse form rather than printing a zero it
/// would have to caveat.
#[derive(Debug, Clone, Copy, Default)]
pub struct ReadSummary {
    pub entries: u64,
    pub logical_bytes: u64,
    /// Members left in place because they already existed (`--keep`).
    pub kept: u64,
    /// Every validated archive member, restored or not. Only the tar path
    /// fills this in (U11): it lets a selective restore report `1 of 3,027`.
    /// `0` means unknown, and the receipt omits the fraction rather than
    /// printing a denominator it invented.
    pub total: u64,
    /// OS-junk members restored (U12, default mode). Only the tar path
    /// fills this in; `junk_kinds` holds the `JunkKind` bits present.
    pub junk_restored: u64,
    pub junk_kinds: u8,
}

impl ReadSummary {
    pub fn counted(&self) -> bool {
        self.entries > 0
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct OutputSummary {
    pub bytes: u64,
    pub checksum_crc32: Option<u32>,
}

static CURRENT_TEMP: Mutex<Option<PathBuf>> = Mutex::new(None);
static HANDLER: Once = Once::new();
static INTERRUPTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static BENCH_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static TRANSACTION_COMMITTING: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

pub fn bench_set_active(active: bool) {
    BENCH_ACTIVE.store(active, std::sync::atomic::Ordering::SeqCst);
}

/// Every cancel token belonging to a job that is currently running, so the
/// signal handler can trip them without knowing which threads they are on.
/// Ctrl-C means "stop everything in this process", so it trips all of them.
static LIVE_CANCELS: Mutex<Vec<crate::interrupt::CancelToken>> = Mutex::new(Vec::new());

thread_local! {
    /// The token of the job running *on this thread*, which is what makes
    /// cancellation per job rather than per process. Every `was_interrupted`
    /// call site in the writers and readers already runs on the job's own
    /// thread, so consulting a thread-local there needs no new plumbing
    /// through the archive code.
    static JOB_CANCEL: std::cell::RefCell<Option<crate::interrupt::CancelToken>> =
        const { std::cell::RefCell::new(None) };
}

/// True when the process is embedded in a host that owns its own lifetime.
///
/// The command line's interrupt handler ends with `exit(130)`, which is right
/// for a process whose only purpose was this job and wrong for an application
/// that happens to be packing something. In embedded mode the handler cancels
/// the running jobs and returns; the jobs then stop themselves, unwind, and
/// clean up their own temporaries, and the host decides what to do next.
static EMBEDDED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Declare that this process is a library host rather than the `xc` binary.
/// Idempotent, and never unset: a process does not stop being a host.
pub fn set_embedded() {
    EMBEDDED.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// Register `token` as this thread's job for as long as the returned guard
/// lives, and expose it to the interrupt handler for the same window.
///
/// Nested scopes on one thread are supported (the previous token is restored
/// on drop), which is what lets an engine operation call another one.
pub struct CancelScope {
    previous: Option<crate::interrupt::CancelToken>,
    token: crate::interrupt::CancelToken,
}

impl CancelScope {
    pub fn enter(token: &crate::interrupt::CancelToken) -> Self {
        let previous = JOB_CANCEL
            .try_with(|slot| slot.replace(Some(token.clone())))
            .unwrap_or(None);
        if let Ok(mut live) = LIVE_CANCELS.lock() {
            live.push(token.clone());
        }
        Self {
            previous,
            token: token.clone(),
        }
    }
}

impl Drop for CancelScope {
    fn drop(&mut self) {
        let _ = JOB_CANCEL.try_with(|slot| slot.replace(self.previous.take()));
        if let Ok(mut live) = LIVE_CANCELS.lock()
            && let Some(index) = live.iter().position(|other| other.same_signal(&self.token))
        {
            live.swap_remove(index);
        }
    }
}

/// Whether this thread's job has been asked to stop.
///
/// `try_with` rather than `with`: this is called from `Drop` paths that can run
/// during thread teardown, where the thread-local is already destroyed. A
/// destroyed slot means the job is over, which is not a cancellation.
fn this_job_cancelled() -> bool {
    JOB_CANCEL
        .try_with(|slot| {
            slot.borrow()
                .as_ref()
                .is_some_and(|token| token.is_cancelled())
        })
        .unwrap_or(false)
}

/// True when the work in progress should stop: a Ctrl-C anywhere in the
/// process, or this particular job's own token.
///
/// Every existing call site asked the first question; adding the second here
/// rather than at each site is what gives per-job cancellation to the writers
/// and readers without threading a token through them.
pub fn was_interrupted() -> bool {
    INTERRUPTED.load(std::sync::atomic::Ordering::SeqCst) || this_job_cancelled()
}

pub fn clear_interrupted() {
    INTERRUPTED.store(false, std::sync::atomic::Ordering::SeqCst);
}

pub(crate) fn set_transaction_committing(active: bool) {
    TRANSACTION_COMMITTING.store(active, std::sync::atomic::Ordering::SeqCst);
}

pub type CreateResult = (
    Outcome,
    Option<Phases>,
    Option<crate::source::PackSummary>,
    OutputSummary,
);

/// Exercise the same read/validation paths used by execution while keeping
/// payloads and extracted output off disk. This is called before the textual
/// plan is emitted so a successful dry-run reflects the real operation.
pub fn dry_run(job: &Job) -> Result<(), Error> {
    match &job.kind {
        Kind::Create { sources, .. } => {
            job.enter_directory()?;
            let walked = crate::source::walk(
                sources,
                &crate::source::WalkOptions {
                    dereference: job.dereference,
                    exclude: &job.exclude,
                    exclude_from: &job.exclude_from,
                    // Dry-run reports unreadable sources instead of creating
                    // an archive, so one bad path does not hide the rest of
                    // the source plan.
                    allow_partial: true,
                    // A dry run shows what a real run would do, junk
                    // policy included (U12 names it below in the plan).
                    junk: !job.include_junk,
                },
            )?;
            eprintln!(
                "dry-run sources: included {}, excluded {}, skipped {}",
                walked.entries.len(),
                walked.excluded,
                walked.skipped
            );
            for entry in &walked.entries {
                eprintln!("include: {}", entry.name.display());
            }
            Ok(())
        }
        Kind::Extract { .. } | Kind::List { .. } | Kind::Test { .. } => {
            let _ = extract::test_archive(job)?;
            eprintln!("dry-run archive: validated complete archive and selection");
            Ok(())
        }
    }
}

pub fn create(job: &Job) -> Result<CreateResult, Error> {
    let Kind::Create { sources, dest } = &job.kind else {
        return Err(Error::usage(
            "internal error: create called without create job",
        ));
    };

    job.enter_directory()?;

    // B7: for null sink, skip preflight dest exists check (we discard)
    let streaming_stdout = dest == Path::new("-");
    if job.sink == crate::plan::Sink::Null || streaming_stdout {
        for s in sources {
            fs::symlink_metadata(s).map_err(|e| Error::io_path(s, e))?;
        }
    } else {
        preflight(sources, dest, job.force)?;
    }
    if job.remove {
        preflight_remove(sources, dest, job.force)?;
    }

    let phased = crate::stats::is_phases(job);
    let mut phases = Phases::default();
    let mut io_summary: Option<crate::source::PackSummary> = None;

    // B7: handle null sink and memory source mode
    let (outcome, output) = if streaming_stdout {
        match job.container {
            Container::Tar => tar::create_stdout(
                job,
                sources,
                phased.then_some(&mut phases),
                Some(&mut io_summary),
            )?,
            Container::Raw => create_raw_stdout(
                job,
                sources,
                phased.then_some(&mut phases),
                Some(&mut io_summary),
            )?,
            Container::SevenZ | Container::Zip => {
                return Err(Error::usage(
                    "selected container requires a seekable output file, not stdout",
                ));
            }
            Container::Rar => return Err(rar_creation_refused()),
        }
    } else {
        if job.volume_size.is_some() {
            volume::preflight(dest)?;
        }
        match job.container {
            Container::Tar => tar::create(
                job,
                sources,
                dest,
                phased.then_some(&mut phases),
                Some(&mut io_summary),
            )?,
            Container::Raw => create_raw(
                job,
                sources,
                dest,
                phased.then_some(&mut phases),
                Some(&mut io_summary),
            )?,
            Container::SevenZ => sevenzip::create(
                job,
                sources,
                dest,
                phased.then_some(&mut phases),
                Some(&mut io_summary),
            )?,
            Container::Zip => zip::create(
                job,
                sources,
                dest,
                phased.then_some(&mut phases),
                Some(&mut io_summary),
            )?,
            Container::Rar => return Err(rar_creation_refused()),
        }
    };
    if let Some(size) = job.volume_size
        && matches!(outcome, Outcome::Success)
    {
        // Both windows are worth naming separately: mid-split leaves the whole
        // archive *and* a partial run of parts, while a finished split has
        // deliberately deleted the archive the user asked for by name.
        crate::interrupt::mark_splitting_volumes();
        volume::split(dest, size)?;
        crate::interrupt::mark_split();
    }
    if let Outcome::Partial { skipped } = &outcome
        && job.allow_partial
    {
        write_omission_report(dest, *skipped)?;
    }
    if job.remove && matches!(outcome, Outcome::Success) {
        remove_sources(sources, job)?;
    }
    Ok((outcome, phased.then_some(phases), io_summary, output))
}

fn write_omission_report(dest: &Path, skipped: u32) -> Result<(), Error> {
    let mut name = dest.as_os_str().to_os_string();
    name.push(".xc-omissions.json");
    let report = PathBuf::from(name);
    let value = serde_json::json!({
        "schema_version": 1,
        "archive": dest,
        "omitted_entries": skipped,
        "diagnostics": "Individual source diagnostics were written to stderr."
    });
    let text = serde_json::to_vec_pretty(&value)
        .map_err(|error| Error::io_path(&report, io::Error::other(error)))?;
    fs::write(&report, text).map_err(|e| Error::io_path(&report, e))?;
    eprintln!("xc: wrote omission report {}", report.display());
    Ok(())
}

fn preflight(sources: &[PathBuf], dest: &Path, force: bool) -> Result<(), Error> {
    if dest.is_dir() {
        return Err(Error::usage(format!(
            "destination {} is a directory",
            crate::shell::quote(dest)
        )));
    }
    if dest.exists() && !force {
        return Err(Error::usage(format!(
            "destination {} already exists (pass --force to overwrite)",
            crate::shell::quote(dest)
        )));
    }
    for s in sources {
        fs::symlink_metadata(s).map_err(|e| Error::io_path(s, e))?;
    }
    Ok(())
}

fn preflight_remove(sources: &[PathBuf], dest: &Path, force: bool) -> Result<(), Error> {
    for s in sources {
        if s == Path::new(".") || s == Path::new("..") {
            return Err(Error::usage(
                "refusing --remove of '.' or '..' (too easy to destroy the working tree)",
            ));
        }
        if dest.starts_with(s) {
            return Err(Error::usage(format!(
                "refusing --remove: destination {} lives inside source {}",
                crate::shell::quote(dest),
                crate::shell::quote(s)
            )));
        }
    }
    use std::io::IsTerminal;
    if !force && !std::io::stdin().is_terminal() {
        return Err(Error::usage(
            "--remove requires --force when stdin is not a TTY",
        ));
    }
    Ok(())
}

fn remove_sources(sources: &[PathBuf], job: &Job) -> Result<(), Error> {
    if !job.force {
        eprint!(
            "xc: delete {} source(s) now that the archive exists? [y/N] ",
            sources.len()
        );
        let mut line = String::new();
        std::io::stdin().read_line(&mut line).map_err(Error::Io)?;
        let ans = line.trim();
        if !ans.eq_ignore_ascii_case("y") && !ans.eq_ignore_ascii_case("yes") {
            if !job.quiet {
                eprintln!("xc: sources kept");
            }
            return Ok(());
        }
    }
    // Only now — the prompt above can still end with the sources untouched, and
    // an interrupt while it is waiting should say they were kept, not that some
    // may be gone.
    crate::interrupt::mark_removing_sources();
    for s in sources {
        let meta = fs::symlink_metadata(s).map_err(|e| Error::io_path(s, e))?;
        if meta.is_dir() {
            fs::remove_dir_all(s).map_err(|e| Error::io_path(s, e))?;
        } else {
            fs::remove_file(s).map_err(|e| Error::io_path(s, e))?;
        }
        if job.verbosity() > 0 {
            eprintln!("removed {}", s.display());
        }
    }
    Ok(())
}

fn create_raw(
    job: &Job,
    sources: &[PathBuf],
    dest: &Path,
    phases: Option<&mut Phases>,
    io_summary: Option<&mut Option<crate::source::PackSummary>>,
) -> Result<(Outcome, OutputSummary), Error> {
    if sources.len() != 1 {
        return Err(Error::usage(
            "raw compression requires exactly one source file",
        ));
    }
    let src = &sources[0];
    // U12: a lone junk source is refused with the filter's name, not
    // compressed into a one-file archive of junk.
    if !job.include_junk
        && let Some((_, sample)) = crate::junk::classify(src)
    {
        return Err(Error::usage(format!(
            "nothing to pack: '{src}' matched the OS-junk filter ({sample}); pass --include-junk to keep such files",
            src = src.display(),
        )));
    }
    let meta = fs::symlink_metadata(src).map_err(|e| Error::io_path(src, e))?;
    let source_snapshot = crate::source::SourceSnapshot::capture(src)?;
    if meta.is_dir() {
        return Err(Error::usage(format!(
            "'{}' is a directory; use a .tar.zst destination to archive it",
            src.display()
        )));
    }
    if job.codec == Codec::None {
        return Err(Error::usage(
            "raw copy of an uncompressed file is not an archive; pass --zstd, --gzip, or --xz",
        ));
    }
    if job.codec == Codec::Gzip && job.verbosity() > 0 && job.threads_requested != 1 {
        eprintln!("xc: gzip is single-threaded; -T is accepted and ignored");
    }

    let attrs = if job.store_xattrs {
        attrs::collect(src, job.dereference)?
    } else {
        attrs::ExtendedAttrs::default()
    };
    let dropped_metadata =
        if let Some(reason) = attrs::drop_reason(&attrs, "raw streams", job.strict_metadata)? {
            eprintln!("xc: {}: {reason}", src.display());
            true
        } else {
            false
        };

    if let Some(slot) = io_summary {
        let ft = meta.file_type();
        let mut counts = EntryCounts {
            total: 1,
            ..EntryCounts::default()
        };
        if ft.is_symlink() {
            counts.symlinks = 1;
        } else if ft.is_file() {
            counts.files = 1;
        } else if ft.is_dir() {
            counts.dirs = 1;
        }
        let logical = if ft.is_file() { meta.len() } else { 0 };
        *slot = Some(crate::source::PackSummary {
            logical_bytes: logical,
            counts,
            junk: crate::source::JunkReport::default(),
        });
    }

    // B7: handle sink and source_mode
    let is_null = job.sink == Sink::Null;
    let memory_data = job.memory_cache.as_ref().and_then(|cache| cache.get(src));

    let mut read_dur = std::time::Duration::ZERO;
    let mut encode_dur = std::time::Duration::ZERO;

    let output = if is_null {
        // Null sink: discard output, count bytes, no file
        let null_sink = NullSink::default();
        let progress = crate::progress::Progress::compression(job);
        let buf = BufWriter::with_capacity(job.buf_size, progress.writer(null_sink));
        let mut enc = crate::codec::EncodeWriter::new(job.codec, buf, &job.tuning())
            .map_err(|e| Error::io_path(dest, e))?;
        if let Some(data) = memory_data {
            // memory mode: write from memory in chunks
            let mut offset = 0;
            while offset < data.len() {
                let end = std::cmp::min(offset + job.buf_size, data.len());
                let chunk = &data[offset..end];
                let t1 = if phases.is_some() {
                    Some(Instant::now())
                } else {
                    None
                };
                enc.write_all(chunk).map_err(|e| Error::io_path(dest, e))?;
                if let Some(t) = t1 {
                    encode_dur += t.elapsed();
                }
                progress.inc(chunk.len() as u64);
                offset = end;
            }
        } else {
            let input = File::open(src).map_err(|e| Error::io_path(src, e))?;
            let mut input = io::BufReader::with_capacity(job.buf_size, input);
            let mut buf8 = vec![0u8; job.buf_size];
            loop {
                let t0 = if phases.is_some() {
                    Some(Instant::now())
                } else {
                    None
                };
                let n = input.read(&mut buf8).map_err(|e| Error::io_path(src, e))?;
                if let Some(t) = t0 {
                    read_dur += t.elapsed();
                }
                if n == 0 {
                    break;
                }
                let t1 = if phases.is_some() {
                    Some(Instant::now())
                } else {
                    None
                };
                enc.write_all(&buf8[..n])
                    .map_err(|e| Error::io_path(dest, e))?;
                if let Some(t) = t1 {
                    encode_dur += t.elapsed();
                }
                progress.inc(n as u64);
            }
        }
        source_snapshot.verify(src)?;
        progress.log_entry(job, src.display(), Some(meta.len()));
        let write_start = phases.is_some().then(Instant::now);
        let mut buf = enc.finish().map_err(|e| Error::io_path(dest, e))?;
        buf.flush().map_err(|e| Error::io_path(dest, e))?;
        let null_sink = buf
            .into_inner()
            .map_err(|e| Error::io_path(dest, e.into_error()))?
            .into_inner();
        let output = null_sink.finish();
        if let Some(ws) = write_start {
            let write_dur = ws.elapsed();
            if let Some(p) = phases {
                p.read = read_dur;
                p.encode = encode_dur;
                p.write = write_dur;
            }
        }
        output
    } else {
        let (temp_path, guard) = open_temp(dest)?;
        let file = File::create(&temp_path).map_err(|e| Error::io_path(&temp_path, e))?;
        let progress = crate::progress::Progress::compression(job);
        let buf = BufWriter::with_capacity(job.buf_size, progress.writer(file));
        let mut enc = crate::codec::EncodeWriter::new(job.codec, buf, &job.tuning())
            .map_err(|e| Error::io_path(&temp_path, e))?;
        if let Some(data) = memory_data {
            let mut offset = 0;
            while offset < data.len() {
                let end = std::cmp::min(offset + job.buf_size, data.len());
                let chunk = &data[offset..end];
                let t1 = if phases.is_some() {
                    Some(Instant::now())
                } else {
                    None
                };
                enc.write_all(chunk)
                    .map_err(|e| Error::io_path(&temp_path, e))?;
                if let Some(t) = t1 {
                    encode_dur += t.elapsed();
                }
                progress.inc(chunk.len() as u64);
                offset = end;
            }
        } else {
            let input = File::open(src).map_err(|e| Error::io_path(src, e))?;
            let mut input = io::BufReader::with_capacity(job.buf_size, input);
            let mut buf8 = vec![0u8; job.buf_size];
            loop {
                let t0 = if phases.is_some() {
                    Some(Instant::now())
                } else {
                    None
                };
                let n = input.read(&mut buf8).map_err(|e| Error::io_path(src, e))?;
                if let Some(t) = t0 {
                    read_dur += t.elapsed();
                }
                if n == 0 {
                    break;
                }
                let t1 = if phases.is_some() {
                    Some(Instant::now())
                } else {
                    None
                };
                enc.write_all(&buf8[..n])
                    .map_err(|e| Error::io_path(&temp_path, e))?;
                if let Some(t) = t1 {
                    encode_dur += t.elapsed();
                }
                progress.inc(n as u64);
            }
        }
        source_snapshot.verify(src)?;
        progress.log_entry(job, src.display(), Some(meta.len()));
        let write_start = phases.is_some().then(Instant::now);
        let mut buf = enc.finish().map_err(|e| Error::io_path(&temp_path, e))?;
        buf.flush().map_err(|e| Error::io_path(&temp_path, e))?;
        let file = buf
            .into_inner()
            .map_err(|e| Error::io_path(&temp_path, e.into_error()))?
            .into_inner();
        file.sync_all().map_err(|e| Error::io_path(&temp_path, e))?;
        drop(file);
        // Get archive bytes via file metadata or counting? For file sink we can get via temp file size before rename
        let temp_meta = std::fs::metadata(&temp_path).map(|m| m.len()).unwrap_or(0);
        commit_temp(&temp_path, dest, &guard)?;
        if let Some(ws) = write_start {
            let write_dur = ws.elapsed();
            if let Some(p) = phases {
                p.read = read_dur;
                p.encode = encode_dur;
                p.write = write_dur;
            }
        }
        // For file sink, archive bytes is file size (or counted). Use temp_meta, but for consistency with null we counted via writer.
        // For file, we can use temp_meta; for null we used counted. For file, we should also use counted if available, but we didn't count. Use temp_meta.
        OutputSummary {
            bytes: temp_meta,
            checksum_crc32: None,
        }
    };

    let outcome = if dropped_metadata {
        Outcome::Partial { skipped: 1 }
    } else {
        Outcome::Success
    };
    Ok((outcome, output))
}

fn create_raw_stdout(
    job: &Job,
    sources: &[PathBuf],
    phases: Option<&mut Phases>,
    io_summary: Option<&mut Option<crate::source::PackSummary>>,
) -> Result<(Outcome, OutputSummary), Error> {
    if sources.len() != 1 {
        return Err(Error::usage(
            "raw compression requires exactly one source file",
        ));
    }
    let src = &sources[0];
    // U12: same lone-junk refusal as `create_raw`.
    if !job.include_junk
        && let Some((_, sample)) = crate::junk::classify(src)
    {
        return Err(Error::usage(format!(
            "nothing to pack: '{src}' matched the OS-junk filter ({sample}); pass --include-junk to keep such files",
            src = src.display(),
        )));
    }
    let meta = fs::symlink_metadata(src).map_err(|e| Error::io_path(src, e))?;
    if meta.is_dir() {
        return Err(Error::usage(format!(
            "'{}' is a directory; use a tar format for stdout archive output",
            src.display()
        )));
    }
    if job.codec == Codec::None {
        return Err(Error::usage(
            "raw compression requires zstd, gzip, or xz when writing stdout",
        ));
    }
    let snapshot = crate::source::SourceSnapshot::capture(src)?;
    if let Some(slot) = io_summary {
        let mut counts = EntryCounts {
            total: 1,
            ..EntryCounts::default()
        };
        if meta.file_type().is_symlink() {
            counts.symlinks = 1;
        } else if meta.is_file() {
            counts.files = 1;
        }
        *slot = Some(crate::source::PackSummary {
            logical_bytes: if meta.is_file() { meta.len() } else { 0 },
            counts,
            junk: crate::source::JunkReport::default(),
        });
    }
    let attrs = if job.store_xattrs {
        attrs::collect(src, job.dereference)?
    } else {
        attrs::ExtendedAttrs::default()
    };
    let dropped =
        if let Some(reason) = attrs::drop_reason(&attrs, "raw streams", job.strict_metadata)? {
            eprintln!("xc: {}: {reason}", src.display());
            true
        } else {
            false
        };
    let started = phases.is_some().then(Instant::now);
    let progress = crate::progress::Progress::compression(job);
    let counted = CountingWriter::new(io::stdout());
    let buf = BufWriter::with_capacity(job.buf_size, progress.writer(counted));
    let mut encoder = crate::codec::EncodeWriter::new(job.codec, buf, &job.tuning())
        .map_err(|e| Error::io_path("-", e))?;
    if let Some(data) = job.memory_cache.as_ref().and_then(|cache| cache.get(src)) {
        for chunk in data.chunks(job.buf_size) {
            encoder
                .write_all(chunk)
                .map_err(|e| Error::io_path("-", e))?;
            progress.inc(chunk.len() as u64);
        }
    } else {
        let input = File::open(src).map_err(|e| Error::io_path(src, e))?;
        let input = io::BufReader::with_capacity(job.buf_size, input);
        let mut input = progress.reader(input);
        io::copy(&mut input, &mut encoder).map_err(|e| Error::io_path("-", e))?;
    }
    snapshot.verify(src)?;
    progress.log_entry(job, src.display(), Some(meta.len()));
    let mut buf = encoder.finish().map_err(|e| Error::io_path("-", e))?;
    buf.flush().map_err(|e| Error::io_path("-", e))?;
    let counted = buf
        .into_inner()
        .map_err(|e| Error::io_path("-", e.into_error()))?
        .into_inner();
    if let Some(phases) = phases {
        phases.read = started.map(|start| start.elapsed()).unwrap_or_default();
        phases.encode = phases.read;
    }
    Ok((
        if dropped {
            Outcome::Partial { skipped: 1 }
        } else {
            Outcome::Success
        },
        OutputSummary {
            bytes: counted.bytes,
            checksum_crc32: None,
        },
    ))
}

pub(crate) fn open_temp(dest: &Path) -> Result<(PathBuf, TempGuard), Error> {
    install_interrupt_handler();
    let mut os = dest.as_os_str().to_os_string();
    os.push(format!(".xc-tmp-{}", std::process::id()));
    let temp_path = PathBuf::from(os);
    let guard = TempGuard::new(temp_path.clone());
    Ok((temp_path, guard))
}

pub(crate) fn commit_temp(temp: &Path, dest: &Path, guard: &TempGuard) -> Result<(), Error> {
    #[cfg(windows)]
    if dest.exists() {
        fs::remove_file(dest).map_err(|e| Error::io_path(dest, e))?;
    }
    fs::rename(temp, dest).map_err(|e| Error::io_path(dest, e))?;
    guard.commit();
    // The rename is the moment the archive becomes real. `guard.commit` clears
    // `CURRENT_TEMP`, so from here the handler finds nothing to delete and used
    // to fall through to "was not written (partial file removed)" while the
    // file it named sat in the directory listing.
    crate::interrupt::mark_written();
    Ok(())
}

pub(crate) struct TempGuard {
    path: PathBuf,
    persist: std::sync::atomic::AtomicBool,
}

impl TempGuard {
    pub(crate) fn new(path: PathBuf) -> Self {
        install_interrupt_handler();
        if let Ok(mut g) = CURRENT_TEMP.lock() {
            *g = Some(path.clone());
        }
        Self {
            path,
            persist: std::sync::atomic::AtomicBool::new(false),
        }
    }

    pub(crate) fn commit(&self) {
        self.persist
            .store(true, std::sync::atomic::Ordering::SeqCst);
        if let Ok(mut g) = CURRENT_TEMP.lock() {
            *g = None;
        }
    }
}

impl Drop for TempGuard {
    fn drop(&mut self) {
        if !self.persist.load(std::sync::atomic::Ordering::SeqCst) {
            remove_temp_path(&self.path);
        }
        if let Ok(mut g) = CURRENT_TEMP.lock()
            && g.as_ref() == Some(&self.path)
        {
            *g = None;
        }
    }
}

/// Arm the handler. Idempotent, and cheap enough to call on every job.
///
/// This used to be reached only through `TempGuard`, i.e. only when a job
/// created staging. `--in-place` creates none — so the one mode that really
/// does leave a half-written directory behind was also the one where Ctrl-C
/// took the default disposition and killed the process without a word.
pub fn install_interrupt_handler() {
    HANDLER.call_once(|| {
        let _ = ctrlc::set_handler(|| {
            use std::sync::atomic::Ordering::SeqCst;
            // Before anything slow: removing a large staging tree is seconds
            // of work, and it is not time the user spent waiting for the job.
            crate::interrupt::stamp();
            // Per-job tokens first: whatever the process decides to do next,
            // every running job has now been told to stop, and each unwinds
            // through its own temp-file cleanup.
            if let Ok(live) = LIVE_CANCELS.lock() {
                for token in live.iter() {
                    token.cancel();
                }
            }
            // A library host owns the process. Cancelling the jobs is the whole
            // of what this handler may do; setting the global flag would poison
            // every later job in a process that is going to keep running, and
            // `exit` would take the host's window down with it.
            if EMBEDDED.load(SeqCst) {
                return;
            }
            // `bench` runs many jobs in one process and reports what it
            // collected, so it only records the key and returns.
            if BENCH_ACTIVE.load(SeqCst) {
                INTERRUPTED.store(true, SeqCst);
                return;
            }
            let committing = TRANSACTION_COMMITTING.load(SeqCst);
            // Inside the commit, finishing is safer than obeying: the journal
            // rolls the whole transaction back afterwards, so the destination
            // ends up untouched either way. The first key press says so
            // instead of appearing to be ignored.
            if committing && !crate::interrupt::commit_warned() {
                crate::interrupt::warn_committing();
                INTERRUPTED.store(true, SeqCst);
                return;
            }
            let left = if committing {
                // A second press inside the commit leaves partly-moved state
                // that no journal will now get to undo.
                crate::interrupt::Left::AbandonedCommit
            } else {
                // Otherwise the registered phase knows: nothing on disk yet,
                // or a destination already committed and one of its tails
                // (volume split, `--remove`) still running.
                crate::interrupt::verdict()
            };
            // Publish the verdict *before* `INTERRUPTED`, which is the flag the
            // working thread polls. `exit` below does not stop that thread, so
            // it may reach `main`'s error branch and report first; this is what
            // makes the two threads agree on the sentence instead of racing to
            // print contradictory ones.
            crate::interrupt::record(left);
            if let Ok(g) = CURRENT_TEMP.lock()
                && let Some(path) = g.as_ref()
            {
                remove_temp_path(path);
            }
            INTERRUPTED.store(true, SeqCst);
            crate::interrupt::report(left);
            std::process::exit(130);
        });
    });
}

fn remove_temp_path(path: &Path) {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => {
            let _ = fs::remove_dir_all(path);
        }
        Ok(_) => {
            let _ = fs::remove_file(path);
        }
        Err(_) => {}
    }
}
