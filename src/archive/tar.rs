use super::{CountingWriter, Outcome, buf_size, commit_temp, open_temp};
use crate::error::Error;
use crate::format::Codec;
use crate::plan::Job;
use crate::source::{self, SourceEntry, WalkOptions, Walked};
use crate::stats::Phases;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

pub fn create(
    job: &Job,
    sources: &[PathBuf],
    dest: &Path,
    phases: Option<&mut Phases>,
    io_summary: Option<&mut Option<(u64, crate::source::EntryCounts)>>,
) -> Result<Outcome, Error> {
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

    let (temp_path, guard) = open_temp(dest)?;
    let file = File::create(&temp_path).map_err(|e| Error::io_path(&temp_path, e))?;
    let buf = BufWriter::with_capacity(buf_size(), file);
    let enc = crate::codec::EncodeWriter::new(job.codec, buf, &job.tuning())
        .map_err(|e| Error::io_path(&temp_path, e))?;
    let counted = CountingWriter::new(enc);
    let progress = crate::progress::Progress::entries(job, walked.entries.len() as u64);
    let (counted, skipped) = write_tar(counted, job, &walked, &progress)?;
    let (enc, _bytes) = counted.into_inner();
    let buf = enc.finish().map_err(|e| Error::io_path(&temp_path, e))?;
    let encode_dur = encode_start.map(|t| t.elapsed()).unwrap_or_default();
    let write_start = phased.then(Instant::now);
    finish_file(buf, &temp_path)?;

    commit_temp(&temp_path, dest, &guard)?;
    let write_dur = write_start.map(|t| t.elapsed()).unwrap_or_default();
    if let Some(p) = phases {
        p.walk = walk_dur;
        // With threaded encoder, read overlaps encode; we report encode as the
        // pipeline time and set read equal to encode to indicate overlap,
        // rather than pretending they sum. See print_phases note.
        p.encode = encode_dur;
        p.read = encode_dur;
        p.write = write_dur;
    }
    if skipped > 0 {
        Ok(Outcome::Partial { skipped })
    } else {
        Ok(Outcome::Success)
    }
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
) -> Result<(W, u32), Error> {
    let mut builder = ::tar::Builder::new(writer);
    builder.follow_symlinks(job.dereference);
    builder.sparse(false);

    let mut skipped = walked.skipped;
    let mut seen_inos: HashMap<(u64, u64), PathBuf> = HashMap::new();

    for entry in &walked.entries {
        match append_entry(&mut builder, job, entry, &mut seen_inos) {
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

    builder.append_path_with_name(&entry.src, &entry.name)
}

fn note_gzip_threads(job: &Job) {
    if job.codec == Codec::Gzip && job.verbosity() > 0 && job.threads_requested != 1 {
        eprintln!("xc: gzip is single-threaded; -T is accepted and ignored");
    }
}
