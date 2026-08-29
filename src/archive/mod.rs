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

mod extract;
mod open;
mod sanitize;
mod sevenzip;
mod tar;

pub use extract::{extract, list, test_archive};

/// Seekable discard sink used by benchmarks. `bytes` is the final logical
/// output length, while the CRC covers the write stream (including rewrites
/// performed by seek-based containers such as 7z).
pub struct NullSink {
    len: u64,
    pos: u64,
    checksum: crc32fast::Hasher,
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

#[derive(Debug, Clone, Copy, Default)]
pub struct OutputSummary {
    pub bytes: u64,
    pub checksum_crc32: Option<u32>,
}

static CURRENT_TEMP: Mutex<Option<PathBuf>> = Mutex::new(None);
static HANDLER: Once = Once::new();
static INTERRUPTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static BENCH_ACTIVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn bench_set_active(active: bool) {
    BENCH_ACTIVE.store(active, std::sync::atomic::Ordering::SeqCst);
}

pub fn was_interrupted() -> bool {
    INTERRUPTED.load(std::sync::atomic::Ordering::SeqCst)
}

pub fn clear_interrupted() {
    INTERRUPTED.store(false, std::sync::atomic::Ordering::SeqCst);
}

pub type CreateResult = (
    Outcome,
    Option<Phases>,
    Option<(u64, EntryCounts)>,
    OutputSummary,
);

pub fn create(job: &Job) -> Result<CreateResult, Error> {
    let Kind::Create { sources, dest } = &job.kind else {
        return Err(Error::usage(
            "internal error: create called without create job",
        ));
    };

    if let Some(dir) = &job.directory {
        std::env::set_current_dir(dir).map_err(|e| Error::io_path(dir, e))?;
    }

    // B7: for null sink, skip preflight dest exists check (we discard)
    if job.sink == crate::plan::Sink::Null {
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
    let need_io = job.stats.is_some();
    let mut phases = Phases::default();
    let mut io_summary: Option<(u64, EntryCounts)> = None;

    // B7: handle null sink and memory source mode
    let (outcome, output) = match job.container {
        Container::Tar => tar::create(
            job,
            sources,
            dest,
            phased.then_some(&mut phases),
            need_io.then_some(&mut io_summary),
        )?,
        Container::Raw => create_raw(
            job,
            sources,
            dest,
            phased.then_some(&mut phases),
            need_io.then_some(&mut io_summary),
        )?,
        Container::SevenZ => sevenzip::create(
            job,
            sources,
            dest,
            phased.then_some(&mut phases),
            need_io.then_some(&mut io_summary),
        )?,
    };
    if job.remove && matches!(outcome, Outcome::Success) {
        remove_sources(sources, job)?;
    }
    Ok((
        outcome,
        phased.then_some(phases),
        need_io.then_some(io_summary).flatten(),
        output,
    ))
}

fn preflight(sources: &[PathBuf], dest: &Path, force: bool) -> Result<(), Error> {
    if dest.is_dir() {
        return Err(Error::usage(format!(
            "destination '{}' is a directory",
            dest.display()
        )));
    }
    if dest.exists() && !force {
        return Err(Error::usage(format!(
            "destination '{}' already exists (pass --force to overwrite)",
            dest.display()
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
                "refusing --remove: destination '{}' lives inside source '{}'",
                dest.display(),
                s.display()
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
    io_summary: Option<&mut Option<(u64, EntryCounts)>>,
) -> Result<(Outcome, OutputSummary), Error> {
    if sources.len() != 1 {
        return Err(Error::usage(
            "raw compression requires exactly one source file",
        ));
    }
    let src = &sources[0];
    let meta = fs::symlink_metadata(src).map_err(|e| Error::io_path(src, e))?;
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
        *slot = Some((logical, counts));
    }

    // B7: handle sink and source_mode
    let is_null = job.sink == Sink::Null;
    let memory_data = job.memory_cache.as_ref().and_then(|cache| cache.get(src));

    let mut read_dur = std::time::Duration::ZERO;
    let mut encode_dur = std::time::Duration::ZERO;

    let output = if is_null {
        // Null sink: discard output, count bytes, no file
        let null_sink = NullSink::default();
        let buf = BufWriter::with_capacity(job.buf_size, null_sink);
        let mut enc = crate::codec::EncodeWriter::new(job.codec, buf, &job.tuning())
            .map_err(|e| Error::io_path(dest, e))?;
        let progress = crate::progress::Progress::bytes(job, meta.len());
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
        crate::progress::log_entry(job, src.display(), Some(meta.len()));
        let write_start = phases.is_some().then(Instant::now);
        let mut buf = enc.finish().map_err(|e| Error::io_path(dest, e))?;
        buf.flush().map_err(|e| Error::io_path(dest, e))?;
        let null_sink = buf
            .into_inner()
            .map_err(|e| Error::io_path(dest, e.into_error()))?;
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
        let buf = BufWriter::with_capacity(job.buf_size, file);
        let mut enc = crate::codec::EncodeWriter::new(job.codec, buf, &job.tuning())
            .map_err(|e| Error::io_path(&temp_path, e))?;
        let progress = crate::progress::Progress::bytes(job, meta.len());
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
        crate::progress::log_entry(job, src.display(), Some(meta.len()));
        let write_start = phases.is_some().then(Instant::now);
        let mut buf = enc.finish().map_err(|e| Error::io_path(&temp_path, e))?;
        buf.flush().map_err(|e| Error::io_path(&temp_path, e))?;
        let file = buf
            .into_inner()
            .map_err(|e| Error::io_path(&temp_path, e.into_error()))?;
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

    Ok((Outcome::Success, output))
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
    Ok(())
}

pub(crate) struct TempGuard {
    path: PathBuf,
    persist: std::sync::atomic::AtomicBool,
}

impl TempGuard {
    fn new(path: PathBuf) -> Self {
        if let Ok(mut g) = CURRENT_TEMP.lock() {
            *g = Some(path.clone());
        }
        Self {
            path,
            persist: std::sync::atomic::AtomicBool::new(false),
        }
    }

    fn commit(&self) {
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
            let _ = fs::remove_file(&self.path);
        }
        if let Ok(mut g) = CURRENT_TEMP.lock()
            && g.as_ref() == Some(&self.path)
        {
            *g = None;
        }
    }
}

fn install_interrupt_handler() {
    HANDLER.call_once(|| {
        let _ = ctrlc::set_handler(|| {
            let bench = BENCH_ACTIVE.load(std::sync::atomic::Ordering::SeqCst);
            if !bench
                && let Ok(g) = CURRENT_TEMP.lock()
                && let Some(path) = g.as_ref()
            {
                let _ = fs::remove_file(path);
            }
            INTERRUPTED.store(true, std::sync::atomic::Ordering::SeqCst);
            if !bench {
                std::process::exit(130);
            }
        });
    });
}
