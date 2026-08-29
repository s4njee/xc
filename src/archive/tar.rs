use super::{NullSink, Outcome, OutputSummary, commit_temp, open_temp};
use crate::error::Error;
use crate::format::Codec;
use crate::plan::{Job, Sink};
use crate::source::{self, SourceEntry, WalkOptions, Walked};
use crate::stats::Phases;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub fn create(
    job: &Job,
    sources: &[PathBuf],
    dest: &Path,
    phases: Option<&mut Phases>,
    io_summary: Option<&mut Option<(u64, crate::source::EntryCounts)>>,
) -> Result<(Outcome, OutputSummary), Error> {
    note_gzip_threads(job);
    let phased = phases.is_some();
    let walk_start = phased.then(Instant::now);

    let walked = source::walk(
        sources,
        &WalkOptions {
            dereference: job.dereference,
            exclude: &job.exclude,
            exclude_from: &job.exclude_from,
        },
    )?;

    if let Some(slot) = io_summary {
        let (logical, counts) = source::summarize_walked(&walked);
        *slot = Some((logical, counts));
    }

    let walk_dur = walk_start.map(|t| t.elapsed()).unwrap_or_default();
    let encode_start = phased.then(Instant::now);

    let memory_cache = job.memory_cache.as_deref();

    // B7: null sink discards output while still counting bytes and checksumming
    let is_null = job.sink == Sink::Null;
    let (outcome, output) = if is_null {
        let null_sink = NullSink::default();
        let buf = BufWriter::with_capacity(job.buf_size, null_sink);
        let enc = crate::codec::EncodeWriter::new(job.codec, buf, &job.tuning())
            .map_err(|e| Error::io_path(dest, e))?;
        let progress = crate::progress::Progress::entries(job, walked.entries.len() as u64);
        let (enc, skipped) = write_tar(enc, job, &walked, &progress, memory_cache)?;
        let mut buf = enc.finish().map_err(|e| Error::io_path(dest, e))?;
        buf.flush().map_err(|e| Error::io_path(dest, e))?;
        let null_sink = buf
            .into_inner()
            .map_err(|e| Error::io_path(dest, e.into_error()))?;
        // No file sync or rename for null sink
        let outcome = if skipped > 0 {
            Outcome::Partial { skipped }
        } else {
            Outcome::Success
        };
        (outcome, null_sink.finish())
    } else {
        let (temp_path, guard) = open_temp(dest)?;
        let file = File::create(&temp_path).map_err(|e| Error::io_path(&temp_path, e))?;
        let buf = BufWriter::with_capacity(job.buf_size, file);
        let enc = crate::codec::EncodeWriter::new(job.codec, buf, &job.tuning())
            .map_err(|e| Error::io_path(&temp_path, e))?;
        let progress = crate::progress::Progress::entries(job, walked.entries.len() as u64);
        let (enc, skipped) = write_tar(enc, job, &walked, &progress, memory_cache)?;
        let buf = enc.finish().map_err(|e| Error::io_path(&temp_path, e))?;
        let encode_dur = encode_start.map(|t| t.elapsed()).unwrap_or_default();
        let write_start = phased.then(Instant::now);
        finish_file(buf, &temp_path)?;
        commit_temp(&temp_path, dest, &guard)?;
        let write_dur = write_start.map(|t| t.elapsed()).unwrap_or_default();
        if let Some(p) = phases {
            p.walk = walk_dur;
            p.encode = encode_dur;
            p.read = encode_dur;
            p.write = write_dur;
        }
        let outcome = if skipped > 0 {
            Outcome::Partial { skipped }
        } else {
            Outcome::Success
        };
        // For null sink we already handled; for file sink we need to handle phases for null case separately
        // For file sink, phases already set above; for null sink we need to set phases here
        if is_null {
            // This branch not reached (is_null false), but keep for completeness
        }
        let bytes = fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
        return Ok((
            outcome,
            OutputSummary {
                bytes,
                checksum_crc32: None,
            },
        ));
    };

    // For null sink, need to set phases (walk/encode/write)
    let encode_dur = encode_start.map(|t| t.elapsed()).unwrap_or_default();
    let write_dur = Duration::default(); // no file write for null
    if let Some(p) = phases {
        p.walk = walk_dur;
        p.encode = encode_dur;
        p.read = encode_dur;
        p.write = write_dur;
    }
    Ok((outcome, output))
}

fn finish_file(mut buf: BufWriter<File>, temp_path: &Path) -> Result<(), Error> {
    buf.flush().map_err(|e| Error::io_path(temp_path, e))?;
    let file = buf
        .into_inner()
        .map_err(|e| Error::io_path(temp_path, e.into_error()))?;
    file.sync_all().map_err(|e| Error::io_path(temp_path, e))?;
    Ok(())
}

fn write_tar<W: Write>(
    writer: W,
    job: &Job,
    walked: &Walked,
    progress: &crate::progress::Progress,
    memory_cache: Option<&HashMap<PathBuf, Vec<u8>>>,
) -> Result<(W, u32), Error> {
    let mut builder = ::tar::Builder::new(writer);
    builder.follow_symlinks(job.dereference);
    builder.sparse(false);

    let mut skipped = walked.skipped;
    let mut seen_inos: HashMap<(u64, u64), PathBuf> = HashMap::new();

    for entry in &walked.entries {
        match append_entry(&mut builder, job, entry, &mut seen_inos, memory_cache) {
            Ok(()) => {
                let size = fs::symlink_metadata(&entry.src)
                    .ok()
                    .map(|m| if m.is_file() { m.len() } else { 0 });
                crate::progress::log_entry(job, entry.name.display(), size);
                progress.set_message(entry.name.display().to_string());
                progress.inc(1);
            }
            Err(e) => {
                eprintln!("xc: {}: {e}", entry.src.display());
                skipped += 1;
                progress.inc(1);
            }
        }
    }

    builder.finish()?;
    let inner = builder.into_inner()?;
    Ok((inner, skipped))
}

fn append_entry<W: Write>(
    builder: &mut ::tar::Builder<W>,
    job: &Job,
    entry: &SourceEntry,
    seen_inos: &mut HashMap<(u64, u64), PathBuf>,
    memory_cache: Option<&HashMap<PathBuf, Vec<u8>>>,
) -> io::Result<()> {
    let meta = fs::symlink_metadata(&entry.src)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if !job.dereference && meta.is_file() && meta.nlink() > 1 {
            let key = (meta.dev(), meta.ino());
            if let Some(first) = seen_inos.get(&key) {
                let mut header = ::tar::Header::new_gnu();
                header.set_entry_type(::tar::EntryType::Link);
                header.set_size(0);
                header.set_mtime(meta.mtime() as u64);
                header.set_mode(meta.mode());
                header.set_uid(meta.uid() as u64);
                header.set_gid(meta.gid() as u64);
                builder.append_link(&mut header, &entry.name, first)?;
                return Ok(());
            }
            seen_inos.insert(key, entry.name.clone());
        }
    }
    #[cfg(not(unix))]
    let _ = (job, seen_inos, &meta);

    // B7: if memory cache is present, use it for file data
    if let Some(cache) = memory_cache
        && meta.is_file()
        && let Some(data) = cache.get(&entry.src)
    {
        let mut header = ::tar::Header::new_gnu();
        header.set_metadata(&meta);
        builder.append_data(&mut header, &entry.name, data.as_slice())?;
        return Ok(());
    }

    builder.append_path_with_name(&entry.src, &entry.name)
}

fn note_gzip_threads(job: &Job) {
    if job.codec == Codec::Gzip && job.verbosity() > 0 && job.threads_requested != 1 {
        eprintln!("xc: gzip is single-threaded; -T is accepted and ignored");
    }
}
