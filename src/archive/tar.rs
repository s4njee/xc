use super::{NullSink, Outcome, OutputSummary, commit_temp, open_temp};
use crate::error::Error;
use crate::format::Codec;
use crate::plan::{Job, Sink};
use crate::source::{self, SourceEntry, WalkOptions, Walked};
use crate::stats::Phases;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

pub fn create(
    job: &Job,
    sources: &[PathBuf],
    dest: &Path,
    phases: Option<&mut Phases>,
    io_summary: Option<&mut Option<source::PackSummary>>,
) -> Result<(Outcome, OutputSummary), Error> {
    note_gzip_threads(job);
    if !job.manifest {
        return create_streaming(job, sources, dest, phases, io_summary);
    }
    let phased = phases.is_some();
    let walk_start = phased.then(Instant::now);
    let progress = crate::progress::Progress::compression(job);
    progress.set_phase("Scanning");

    let walked = source::walk(
        sources,
        &WalkOptions {
            dereference: job.dereference,
            exclude: &job.exclude,
            exclude_from: &job.exclude_from,
            allow_partial: job.allow_partial,
            junk: !job.include_junk,
        },
    )?;

    if let Some(slot) = io_summary {
        *slot = Some(source::summarize_walked_linked(&walked, !job.dereference));
    }

    let walk_dur = walk_start.map(|t| t.elapsed()).unwrap_or_default();
    progress.set_phase("Compressing");
    let encode_start = phased.then(Instant::now);
    let manifest = job
        .manifest
        .then(|| crate::manifest::build(&walked.entries, job.dereference))
        .transpose()?;
    let manifest_signature = match (&manifest, &job.manifest_signing_key) {
        (Some(bytes), Some(key)) => Some(crate::manifest::sign(bytes, key)?),
        _ => None,
    };

    let memory_cache = job.memory_cache.as_deref();

    // B7: null sink discards output while still counting bytes and checksumming
    let is_null = job.sink == Sink::Null;
    let (outcome, output) = if is_null {
        let null_sink = NullSink::default();
        let buf = BufWriter::with_capacity(job.buf_size, progress.writer(null_sink));
        let enc = crate::codec::EncodeWriter::new(job.codec, buf, &job.tuning())
            .map_err(|e| Error::io_path(dest, e))?;
        let (enc, skipped) = write_tar(
            enc,
            job,
            &walked,
            &progress,
            memory_cache,
            manifest.as_deref(),
            manifest_signature.as_deref(),
        )?;
        let mut buf = enc.finish().map_err(|e| Error::io_path(dest, e))?;
        buf.flush().map_err(|e| Error::io_path(dest, e))?;
        let null_sink = buf
            .into_inner()
            .map_err(|e| Error::io_path(dest, e.into_error()))?
            .into_inner();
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
        let buf = BufWriter::with_capacity(job.buf_size, progress.writer(file));
        let enc = crate::codec::EncodeWriter::new(job.codec, buf, &job.tuning())
            .map_err(|e| Error::io_path(&temp_path, e))?;
        let (enc, skipped) = write_tar(
            enc,
            job,
            &walked,
            &progress,
            memory_cache,
            manifest.as_deref(),
            manifest_signature.as_deref(),
        )?;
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

/// Normal tar creation writes entries as `WalkDir` discovers them. Embedded
/// manifests intentionally use the collected path above because their digest
/// is defined over the complete member set.
fn create_streaming(
    job: &Job,
    sources: &[PathBuf],
    dest: &Path,
    phases: Option<&mut Phases>,
    io_summary: Option<&mut Option<source::PackSummary>>,
) -> Result<(Outcome, OutputSummary), Error> {
    let started = phases.is_some().then(Instant::now);
    let progress = crate::progress::Progress::compression(job);
    // U1: this path writes the first member before the tree has been walked,
    // so the total has to arrive from somewhere else. Count alongside, and let
    // the bar promote itself when the answer lands. The counter walks with
    // the same options as the real walk, junk filter included (U12).
    progress.attach_counter(crate::progress::count_in_background(
        sources,
        job.dereference,
        &job.exclude,
        &job.exclude_from,
        !job.include_junk,
    ));
    let memory_cache = job.memory_cache.as_deref();
    let (skipped, summary, output) = if job.sink == Sink::Null {
        let buf = BufWriter::with_capacity(job.buf_size, progress.writer(NullSink::default()));
        let enc = crate::codec::EncodeWriter::new(job.codec, buf, &job.tuning())
            .map_err(|e| Error::io_path(dest, e))?;
        let (enc, skipped, summary) =
            write_tar_streaming(enc, job, sources, &progress, memory_cache)?;
        let mut buf = enc.finish().map_err(|e| Error::io_path(dest, e))?;
        buf.flush().map_err(|e| Error::io_path(dest, e))?;
        let sink = buf
            .into_inner()
            .map_err(|e| Error::io_path(dest, e.into_error()))?
            .into_inner();
        (skipped, summary, sink.finish())
    } else {
        let (temp_path, guard) = open_temp(dest)?;
        let file = File::create(&temp_path).map_err(|e| Error::io_path(&temp_path, e))?;
        let buf = BufWriter::with_capacity(job.buf_size, progress.writer(file));
        let enc = crate::codec::EncodeWriter::new(job.codec, buf, &job.tuning())
            .map_err(|e| Error::io_path(&temp_path, e))?;
        let (enc, skipped, summary) =
            write_tar_streaming(enc, job, sources, &progress, memory_cache)?;
        let buf = enc.finish().map_err(|e| Error::io_path(&temp_path, e))?;
        finish_file(buf, &temp_path)?;
        let bytes = fs::metadata(&temp_path).map(|meta| meta.len()).unwrap_or(0);
        commit_temp(&temp_path, dest, &guard)?;
        (
            skipped,
            summary,
            OutputSummary {
                bytes,
                checksum_crc32: None,
            },
        )
    };
    if let Some(slot) = io_summary {
        *slot = Some(summary);
    }
    if let Some(phases) = phases {
        phases.encode = started.map(|time| time.elapsed()).unwrap_or_default();
        phases.read = phases.encode;
    }
    Ok((
        if skipped > 0 {
            Outcome::Partial { skipped }
        } else {
            Outcome::Success
        },
        output,
    ))
}

/// Stream tar output directly to stdout.  This path intentionally has no
/// temporary destination or rename, so callers can compose it with pipes.
pub fn create_stdout(
    job: &Job,
    sources: &[PathBuf],
    phases: Option<&mut Phases>,
    io_summary: Option<&mut Option<source::PackSummary>>,
) -> Result<(Outcome, OutputSummary), Error> {
    note_gzip_threads(job);
    if !job.manifest {
        return create_streaming_stdout(job, sources, phases, io_summary);
    }
    let walk_start = phases.is_some().then(Instant::now);
    let progress = crate::progress::Progress::compression(job);
    progress.set_phase("Scanning");
    let walked = source::walk(
        sources,
        &WalkOptions {
            dereference: job.dereference,
            exclude: &job.exclude,
            exclude_from: &job.exclude_from,
            allow_partial: job.allow_partial,
            junk: !job.include_junk,
        },
    )?;
    if let Some(slot) = io_summary {
        *slot = Some(source::summarize_walked_linked(&walked, !job.dereference));
    }
    let walk_dur = walk_start
        .map(|started| started.elapsed())
        .unwrap_or_default();
    progress.set_phase("Compressing");
    let encode_start = phases.is_some().then(Instant::now);
    let counted = super::CountingWriter::new(io::stdout());
    let buf = BufWriter::with_capacity(job.buf_size, progress.writer(counted));
    let enc = crate::codec::EncodeWriter::new(job.codec, buf, &job.tuning())
        .map_err(|e| Error::io_path("-", e))?;
    let manifest = job
        .manifest
        .then(|| crate::manifest::build(&walked.entries, job.dereference))
        .transpose()?;
    let manifest_signature = match (&manifest, &job.manifest_signing_key) {
        (Some(bytes), Some(key)) => Some(crate::manifest::sign(bytes, key)?),
        _ => None,
    };
    let (enc, skipped) = write_tar(
        enc,
        job,
        &walked,
        &progress,
        job.memory_cache.as_deref(),
        manifest.as_deref(),
        manifest_signature.as_deref(),
    )?;
    let mut buf = enc.finish().map_err(|e| Error::io_path("-", e))?;
    buf.flush().map_err(|e| Error::io_path("-", e))?;
    let counted = buf
        .into_inner()
        .map_err(|e| Error::io_path("-", e.into_error()))?
        .into_inner();
    if let Some(phases) = phases {
        phases.walk = walk_dur;
        phases.encode = encode_start
            .map(|started| started.elapsed())
            .unwrap_or_default();
        phases.read = phases.encode;
    }
    let outcome = if skipped > 0 {
        Outcome::Partial { skipped }
    } else {
        Outcome::Success
    };
    Ok((
        outcome,
        OutputSummary {
            bytes: counted.bytes,
            checksum_crc32: None,
        },
    ))
}

fn create_streaming_stdout(
    job: &Job,
    sources: &[PathBuf],
    phases: Option<&mut Phases>,
    io_summary: Option<&mut Option<source::PackSummary>>,
) -> Result<(Outcome, OutputSummary), Error> {
    let started = phases.is_some().then(Instant::now);
    let progress = crate::progress::Progress::compression(job);
    let counted = super::CountingWriter::new(io::stdout());
    let buf = BufWriter::with_capacity(job.buf_size, progress.writer(counted));
    let enc = crate::codec::EncodeWriter::new(job.codec, buf, &job.tuning())
        .map_err(|e| Error::io_path("-", e))?;
    let (enc, skipped, summary) =
        write_tar_streaming(enc, job, sources, &progress, job.memory_cache.as_deref())?;
    let mut buf = enc.finish().map_err(|e| Error::io_path("-", e))?;
    buf.flush().map_err(|e| Error::io_path("-", e))?;
    let counted = buf
        .into_inner()
        .map_err(|e| Error::io_path("-", e.into_error()))?
        .into_inner();
    if let Some(slot) = io_summary {
        *slot = Some(summary);
    }
    if let Some(phases) = phases {
        phases.encode = started.map(|time| time.elapsed()).unwrap_or_default();
        phases.read = phases.encode;
    }
    Ok((
        if skipped > 0 {
            Outcome::Partial { skipped }
        } else {
            Outcome::Success
        },
        OutputSummary {
            bytes: counted.bytes,
            checksum_crc32: None,
        },
    ))
}

fn finish_file(
    mut buf: BufWriter<crate::progress::ProgressWriter<File>>,
    temp_path: &Path,
) -> Result<(), Error> {
    buf.flush().map_err(|e| Error::io_path(temp_path, e))?;
    let file = buf
        .into_inner()
        .map_err(|e| Error::io_path(temp_path, e.into_error()))?
        .into_inner();
    file.sync_all().map_err(|e| Error::io_path(temp_path, e))?;
    Ok(())
}

fn write_tar<W: Write>(
    writer: W,
    job: &Job,
    walked: &Walked,
    progress: &crate::progress::Progress,
    memory_cache: Option<&HashMap<PathBuf, Vec<u8>>>,
    manifest: Option<&[u8]>,
    manifest_signature: Option<&[u8]>,
) -> Result<(W, u32), Error> {
    let mut builder = ::tar::Builder::new(writer);
    builder.follow_symlinks(job.dereference);
    builder.sparse(false);

    let mut skipped = walked.skipped;
    if skipped > 0 && !job.allow_partial {
        return Err(Error::io_path(
            "source walk",
            io::Error::other("a source could not be walked"),
        ));
    }
    let mut seen_inos: HashMap<(u64, u64), PathBuf> = HashMap::new();

    for entry in &walked.entries {
        // E1-S5: the one cancellation check on the pack side. Returning an
        // error here rather than breaking is deliberate -- the caller's
        // `TempGuard` is what removes the half-written archive, and it only
        // runs its cleanup when the pack does not succeed.
        if super::was_interrupted() {
            return Err(Error::Interrupted);
        }
        // The walk already recorded this; re-`stat`ing purely to report a size
        // cost one syscall per entry, even under `-q` where nothing reads it.
        let size = Some(if entry.snapshot.is_file() {
            entry.snapshot.len()
        } else {
            0
        });
        progress.log_entry(job, entry.name.display(), size);
        progress.set_message(entry.name.display());
        match append_entry(
            &mut builder,
            job,
            entry,
            &mut seen_inos,
            memory_cache,
            progress,
        ) {
            Ok(()) => {}
            Err(e) => {
                if !job.allow_partial {
                    return Err(e);
                }
                eprintln!("xc: {}: {e}", entry.src.display());
                skipped += 1;
            }
        }
    }

    if let Some(manifest) = manifest {
        let mut header = ::tar::Header::new_gnu();
        header.set_size(manifest.len() as u64);
        header.set_mode(0o600);
        header.set_mtime(0);
        builder
            .append_data(&mut header, crate::manifest::MEMBER_NAME, manifest)
            .map_err(|e| Error::io_path(crate::manifest::MEMBER_NAME, e))?;
    }
    if let Some(signature) = manifest_signature {
        let mut header = ::tar::Header::new_gnu();
        header.set_size(signature.len() as u64);
        header.set_mode(0o600);
        header.set_mtime(0);
        header.set_cksum();
        builder
            .append_data(
                &mut header,
                crate::manifest::SIGNATURE_MEMBER_NAME,
                signature,
            )
            .map_err(|e| Error::io_path(crate::manifest::SIGNATURE_MEMBER_NAME, e))?;
    }

    builder.finish()?;
    let inner = builder.into_inner()?;
    Ok((inner, skipped))
}

/// Whether this entry is a further name for an inode already written, so its
/// data is about to be stored as a link header rather than a copy. Mirrors the
/// condition in [`append_entry`], and reads the same map.
///
/// The identity comes from the walk snapshot, which captured `nlink` alongside
/// the rest of the metadata, so asking costs nothing. `hard_link_id` is `None`
/// for a file with a single name -- which cannot be a repeat -- and `None` off
/// unix, where `append_entry` writes no link headers at all and every name
/// really does carry its own copy of the data.
fn repeats_a_hard_link(
    job: &Job,
    snapshot: &source::SourceSnapshot,
    seen_inos: &HashMap<(u64, u64), PathBuf>,
) -> bool {
    !job.dereference
        && snapshot
            .hard_link_id()
            .is_some_and(|id| seen_inos.contains_key(&id))
}

fn write_tar_streaming<W: Write>(
    writer: W,
    job: &Job,
    sources: &[PathBuf],
    progress: &crate::progress::Progress,
    memory_cache: Option<&HashMap<PathBuf, Vec<u8>>>,
) -> Result<(W, u32, crate::source::PackSummary), Error> {
    let mut builder = ::tar::Builder::new(writer);
    builder.follow_symlinks(job.dereference);
    builder.sparse(false);
    let mut seen_inos = HashMap::new();
    let mut skipped = 0u32;
    let mut logical = 0u64;
    let mut counts = crate::source::EntryCounts::default();
    let (walk_skipped, _, walk_junk) = source::walk_stream(
        sources,
        &WalkOptions {
            dereference: job.dereference,
            exclude: &job.exclude,
            exclude_from: &job.exclude_from,
            allow_partial: job.allow_partial,
            junk: !job.include_junk,
        },
        |entry| {
            // E1-S5, streaming twin of the check in `write_tar`. The walk
            // stops on the first error, and the `TempGuard` above removes the
            // partial archive on the way out.
            if super::was_interrupted() {
                return Err(Error::Interrupted);
            }
            // Streaming twin of the reuse in `write_tar`: the walk already
            // recorded what this entry is and how big it is, and re-`stat`ing
            // purely to classify it cost one syscall per entry on the default
            // pack path, even under `-q` where nothing reads the tally.
            let file_type = entry.snapshot.file_type();
            counts.total += 1;
            if file_type.is_dir() {
                counts.dirs += 1;
            } else if file_type.is_symlink() {
                counts.symlinks += 1;
            } else {
                counts.files += 1;
                // A hard link's data is written once: `append_entry` gives the
                // second and later names of an inode a link header with no
                // payload. Charging the size again would report an input the
                // archive never held, and a compression ratio to match (U4).
                // `seen_inos` is the table `append_entry` is about to add this
                // entry to, so the answer here is the writer's own, not a
                // second guess at it.
                if file_type.is_file() && !repeats_a_hard_link(job, &entry.snapshot, &seen_inos) {
                    logical += entry.snapshot.len();
                }
            }
            let size = if file_type.is_file() {
                entry.snapshot.len()
            } else {
                0
            };
            progress.log_entry(job, entry.name.display(), Some(size));
            progress.set_message(entry.name.display());
            progress.entry_done();
            match append_entry(
                &mut builder,
                job,
                &entry,
                &mut seen_inos,
                memory_cache,
                progress,
            ) {
                Ok(()) => Ok(()),
                Err(error) if job.allow_partial => {
                    eprintln!("xc: {}: {error}", entry.src.display());
                    skipped += 1;
                    Ok(())
                }
                Err(error) => Err(error),
            }
        },
    )?;
    skipped += walk_skipped;
    builder.finish()?;
    let summary = crate::source::PackSummary {
        logical_bytes: logical,
        counts,
        junk: walk_junk,
    };
    Ok((builder.into_inner()?, skipped, summary))
}

/// Open a source file for archiving.
///
/// `O_NOFOLLOW` on unix: the caller only reaches here when the walk saw a
/// regular file, so a symlink at this path now means the entry was swapped
/// between the walk and the read. Refusing to open it turns a potential
/// symlink-substitution race into a plain error, and the snapshot check on the
/// resulting descriptor catches the rest.
fn open_source(path: &Path) -> Result<File, Error> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(path)
            .map_err(|e| Error::io_path(path, e))
    }
    #[cfg(not(unix))]
    {
        // No `O_NOFOLLOW`. The nearest honest equivalent is to ask what is at
        // the path and refuse a link immediately before opening it: that turns
        // the common case of a swapped entry into the same plain error unix
        // gets, but the check is not atomic with the open, so it narrows the
        // window rather than closing it. The snapshot check on the resulting
        // handle still has to agree afterwards, which is what catches the rest.
        let meta = fs::symlink_metadata(path).map_err(|e| Error::io_path(path, e))?;
        if meta.is_symlink() {
            return Err(Error::io_path(
                path,
                io::Error::other("source changed while it was being archived"),
            ));
        }
        File::open(path).map_err(|e| Error::io_path(path, e))
    }
}

fn append_entry<W: Write>(
    builder: &mut ::tar::Builder<W>,
    job: &Job,
    entry: &SourceEntry,
    seen_inos: &mut HashMap<(u64, u64), PathBuf>,
    memory_cache: Option<&HashMap<PathBuf, Vec<u8>>>,
    progress: &crate::progress::Progress,
) -> Result<(), Error> {
    // Metadata is obtained once, and verified against the walk snapshot from
    // that same observation rather than from a second `stat`. For a regular
    // file it comes from `fstat` on the descriptor the data will be read
    // through, so the check and the read cannot disagree about which file they
    // mean.
    let (meta, source) = if entry.snapshot.is_file() {
        let file = open_source(&entry.src)?;
        let meta = file.metadata().map_err(|e| Error::io_path(&entry.src, e))?;
        entry.snapshot.verify_metadata(&entry.src, &meta)?;
        (meta, Some(file))
    } else {
        let meta = fs::symlink_metadata(&entry.src).map_err(|e| Error::io_path(&entry.src, e))?;
        entry.snapshot.verify_metadata(&entry.src, &meta)?;
        (meta, None)
    };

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
                entry.snapshot.verify(&entry.src)?;
                return Ok(());
            }
            seen_inos.insert(key, entry.name.clone());
        }
    }
    #[cfg(not(unix))]
    let _ = (job, seen_inos, &meta);

    if job.store_xattrs {
        append_extended_metadata(builder, &entry.src, job.dereference, meta.is_dir())?;
    }

    // B7: if memory cache is present, use it for file data
    if let Some(cache) = memory_cache
        && meta.is_file()
        && let Some(data) = cache.get(&entry.src)
    {
        let mut header = ::tar::Header::new_gnu();
        header.set_metadata(&meta);
        builder.append_data(&mut header, &entry.name, progress.reader(data.as_slice()))?;
        entry.snapshot.verify(&entry.src)?;
        return Ok(());
    }

    if meta.is_file() {
        // A10: preserve holes when the filesystem exposes them. Detection never
        // reads hole bytes; the dense fallback covers filesystems without
        // SEEK_HOLE/SEEK_DATA support.
        //
        // Detection used to open the file itself and the read opened it again.
        // One descriptor now serves detection, the data read, and the closing
        // A7 check, so a regular file costs one `openat` rather than two.
        let mut file = match source {
            Some(file) => file,
            // The walk saw a regular file but this is not one any more.
            None => {
                return Err(Error::io_path(
                    &entry.src,
                    io::Error::other("source changed while it was being archived"),
                ));
            }
        };
        // Most trees contain no sparse files at all, and `fstat` already
        // proves it for each one. Skipping the probe also skips the rewind it
        // would make necessary, so a dense file costs no `lseek` at all.
        if !crate::sparse::is_provably_dense(&meta) {
            if let Some(sparse_map) = crate::sparse::detect_sparse_file(&file, &meta)
                .map_err(|e| Error::io_path(&entry.src, e))?
            {
                drop(file);
                return append_sparse_file(builder, entry, &meta, &sparse_map, progress);
            }
            // Probing moved the file offset; rewind before streaming.
            file.seek(SeekFrom::Start(0))
                .map_err(|e| Error::io_path(&entry.src, e))?;
        }
        let mut header = ::tar::Header::new_gnu();
        header.set_metadata(&meta);
        if job.allow_partial {
            // The spool exists for this mode alone. `--allow-partial` keeps
            // going after a member fails, so a member must never be *started*
            // unless its source can be read in full -- otherwise a failure
            // half-way through leaves member data that disagrees with the size
            // already committed to its header, and the archive is malformed.
            // Reading to a private copy first is what buys that guarantee.
            let spool = source::spool_regular_file(&entry.src, &entry.snapshot)?;
            builder.append_data(&mut header, &entry.name, progress.reader(spool))?;
            return Ok(());
        }
        // Default path: stream the source straight into the container. Without
        // `--allow-partial` any error aborts the whole archive, and the archive
        // is a temporary file committed by rename, so a torn member can never
        // be published -- which is the only thing the spool was protecting.
        // Skipping it removes a full write and re-read of every packed byte.
        //
        // A7 still holds: the snapshot is verified before the read starts and
        // again after it finishes, so a source that changed size or identity
        // underneath us fails the archive closed.
        // `impl Read for &File` lets the writer borrow the descriptor, so the
        // A7 check below can still `fstat` it. Duplicating the handle instead
        // cost an `fcntl` and a second `close` on every entry.
        builder.append_data(&mut header, &entry.name, progress.reader(&file))?;
        // A7 close-out, again via the descriptor rather than the path.
        let after = file.metadata().map_err(|e| Error::io_path(&entry.src, e))?;
        entry.snapshot.verify_metadata(&entry.src, &after)?;
        return Ok(());
    }

    builder.append_path_with_name(&entry.src, &entry.name)?;
    entry.snapshot.verify(&entry.src)
}

/// Largest sparse map that fits in the GNU main header.
const GNU_SPARSE_HEADER_ENTRIES: usize = 4;

/// Append a regular file whose holes were detected (A10).
///
/// Uses the documented GNU sparse layout (typeflag `S`): the main header holds
/// the file's metadata, the on-archive (packed) byte count in its size field,
/// the logical size in the GNU `real_size` field, and the first map entries.
/// Extra entries go in chained 512-byte extension headers, and only real data
/// blocks are copied into the archive. `append_data` still handles path
/// encoding (including GNU long names) and 512-byte zero padding, so the data
/// reader it copies is the extension headers followed by the packed extent
/// bytes. GNU tar and bsdtar read this representation; if nothing detects
/// holes, the dense fallback in `append_entry` writes a plain file instead.
fn append_sparse_file<W: Write>(
    builder: &mut ::tar::Builder<W>,
    entry: &SourceEntry,
    meta: &fs::Metadata,
    sparse_map: &crate::sparse::SparseMap,
    progress: &crate::progress::Progress,
) -> Result<(), Error> {
    // Read only the data runs into a private spool; holes are never read.
    // This keeps the same well-formedness contract as dense files: the member
    // starts only after the source snapshot of every extent succeeds.
    let mut spool = crate::sparse::spool_sparse_extents(&entry.src, sparse_map, &entry.snapshot)?;

    let encoded = sparse_map.encoded_blocks();
    let mut header = ::tar::Header::new_gnu();
    header.set_metadata(meta);
    header.set_entry_type(::tar::EntryType::GNUSparse);
    // The header size field carries the packed bytes stored below; the logical
    // size goes into the GNU real_size field (Header::size() reports that on
    // read for sparse entries).
    header.set_size(sparse_map.on_disk_size);
    {
        let gnu = header
            .as_gnu_mut()
            .ok_or_else(|| Error::usage("internal error: GNU sparse header has no GNU magic"))?;
        gnu.set_real_size(sparse_map.logical_size);
        for (i, block) in encoded.iter().take(GNU_SPARSE_HEADER_ENTRIES).enumerate() {
            gnu.sparse[i].set_offset(block.offset);
            gnu.sparse[i].set_length(block.len);
        }
        gnu.set_is_extended(encoded.len() > GNU_SPARSE_HEADER_ENTRIES);
    }

    let data = if encoded.len() > GNU_SPARSE_HEADER_ENTRIES {
        let mut stream = tempfile::tempfile().map_err(Error::Io)?;
        write_sparse_ext_headers(&mut stream, &encoded)?;
        // Extension headers must precede the packed data in the archive, so
        // they go at the front of the stream `append_data` copies.
        spool.seek(SeekFrom::Start(0)).map_err(Error::Io)?;
        io::copy(&mut spool, &mut stream).map_err(Error::Io)?;
        stream.seek(SeekFrom::Start(0)).map_err(Error::Io)?;
        stream
    } else {
        spool.seek(SeekFrom::Start(0)).map_err(Error::Io)?;
        spool
    };

    builder
        .append_data(&mut header, &entry.name, progress.reader(data))
        .map_err(|e| Error::io_path(&entry.src, e))?;
    entry.snapshot.verify(&entry.src)?;
    Ok(())
}

fn write_sparse_ext_headers<W: Write>(
    mut writer: W,
    encoded: &[crate::sparse::SparseBlock],
) -> Result<(), Error> {
    let mut iter = encoded.iter().skip(GNU_SPARSE_HEADER_ENTRIES).peekable();
    while iter.peek().is_some() {
        let mut ext = ::tar::GnuExtSparseHeader::new();
        for slot in ext.sparse.iter_mut() {
            match iter.next() {
                Some(block) => {
                    slot.set_offset(block.offset);
                    slot.set_length(block.len);
                }
                None => break,
            }
        }
        ext.set_is_extended(iter.peek().is_some());
        writer.write_all(ext.as_bytes()).map_err(Error::Io)?;
    }
    Ok(())
}

fn append_extended_metadata<W: Write>(
    builder: &mut ::tar::Builder<W>,
    path: &Path,
    follow: bool,
    is_dir: bool,
) -> Result<(), Error> {
    let attrs = super::attrs::collect_with_dir_hint(path, follow, Some(is_dir))?;
    let records = super::attrs::pax_records(&attrs);
    if records.is_empty() {
        return Ok(());
    }
    let refs: Vec<(&str, &[u8])> = records
        .iter()
        .map(|(key, value)| (key.as_str(), value.as_slice()))
        .collect();
    builder
        .append_pax_extensions(refs)
        .map_err(|e| Error::io_path(path, e))
}

fn note_gzip_threads(job: &Job) {
    if job.codec == Codec::Gzip && job.verbosity() > 0 && job.threads_requested != 1 {
        eprintln!("xc: gzip is single-threaded; -T is accepted and ignored");
    }
}
