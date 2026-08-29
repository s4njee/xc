//! 7z container path. Not a stream codec — see plan.md §5.

use super::extract::prepare_output_path;
use super::sanitize;
use super::{NullSink, Outcome, OutputSummary, commit_temp, open_temp};
use crate::error::Error;
use crate::plan::{Job, Sink};
use crate::source::{self, SourceEntry, WalkOptions};
use crate::stats::Phases;
use sevenz_rust2::encoder_options::Lzma2Options;
use sevenz_rust2::{ArchiveEntry, ArchiveReader, ArchiveWriter, Password};
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const MT_CHUNK: u64 = 4 * 1024 * 1024;

pub fn create(
    job: &Job,
    sources: &[PathBuf],
    dest: &Path,
    phases: Option<&mut Phases>,
    io_summary: Option<&mut Option<(u64, crate::source::EntryCounts)>>,
) -> Result<(Outcome, OutputSummary), Error> {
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

    let is_null = job.sink == Sink::Null;
    let (outcome, output) = if is_null {
        let null_sink = NullSink::default();
        let mut writer = ArchiveWriter::new(null_sink).map_err(|e| sz_io(dest, e))?;
        writer.set_encrypt_header(false);
        writer.set_content_methods(vec![lzma2_method(job).into()]);

        let progress = crate::progress::Progress::entries(job, walked.entries.len() as u64);
        let mut skipped = walked.skipped;
        for entry in &walked.entries {
            match add_entry(&mut writer, job, entry, memory_cache) {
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

        let null_sink = writer.finish().map_err(|e| Error::io_path(dest, e))?;
        let outcome = if skipped > 0 {
            Outcome::Partial { skipped }
        } else {
            Outcome::Success
        };
        (outcome, null_sink.finish())
    } else {
        let (temp_path, guard) = open_temp(dest)?;
        let file = File::create(&temp_path).map_err(|e| Error::io_path(&temp_path, e))?;
        let mut writer = ArchiveWriter::new(file).map_err(|e| sz_io(&temp_path, e))?;
        writer.set_encrypt_header(false);
        writer.set_content_methods(vec![lzma2_method(job).into()]);

        let progress = crate::progress::Progress::entries(job, walked.entries.len() as u64);
        let mut skipped = walked.skipped;
        for entry in &walked.entries {
            match add_entry(&mut writer, job, entry, memory_cache) {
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

        let file = writer.finish().map_err(|e| Error::io_path(&temp_path, e))?;
        let bytes = file.metadata().map(|m| m.len()).unwrap_or(0);
        let encode_dur = encode_start.map(|t| t.elapsed()).unwrap_or_default();
        let write_start = phased.then(Instant::now);
        file.sync_all().map_err(|e| Error::io_path(&temp_path, e))?;
        drop(file);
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
        // For null sink we handled phases after; for file we already set, so return early
        return Ok((
            outcome,
            OutputSummary {
                bytes,
                checksum_crc32: None,
            },
        ));
    };

    // For null sink, set phases (no file write)
    let encode_dur = encode_start.map(|t| t.elapsed()).unwrap_or_default();
    if let Some(p) = phases {
        p.walk = walk_dur;
        p.encode = encode_dur;
        p.read = encode_dur;
        p.write = Duration::default();
    }
    Ok((outcome, output))
}

struct ExtractOpts<'a> {
    strip_components: u32,
    threads: u32,
    verbose: u8,
    quiet: bool,
    exclude: &'a [String],
    exclude_from: &'a [PathBuf],
    write: bool,
}

pub fn extract(job: &Job, archive: &Path, dest_dir: &Path) -> Result<Outcome, Error> {
    extract_into(
        archive,
        dest_dir,
        ExtractOpts {
            strip_components: job.strip_components,
            threads: job.threads,
            verbose: job.verbosity(),
            quiet: job.quiet,
            exclude: &job.exclude,
            exclude_from: &job.exclude_from,
            write: true,
        },
    )
}

pub fn list(archive: &Path, verbose: u8) -> Result<Outcome, Error> {
    let reader =
        ArchiveReader::open(archive, Password::empty()).map_err(|e| sz_corrupt(archive, e))?;
    for entry in &reader.archive().files {
        if verbose >= 2 {
            writeln!(io::stdout(), "{}\t{}", entry.size, entry.name())?;
        } else {
            writeln!(io::stdout(), "{}", entry.name())?;
        }
    }
    Ok(Outcome::Success)
}

pub fn test_archive(archive: &Path, threads: u32) -> Result<Outcome, Error> {
    extract_into(
        archive,
        Path::new("."),
        ExtractOpts {
            strip_components: 0,
            threads,
            verbose: 0,
            quiet: true,
            exclude: &[],
            exclude_from: &[],
            write: false,
        },
    )
}

fn extract_into(archive: &Path, dest_dir: &Path, opts: ExtractOpts<'_>) -> Result<Outcome, Error> {
    let dest_canon = if opts.write {
        if dest_dir.exists() && !dest_dir.is_dir() {
            return Err(Error::usage(format!(
                "destination '{}' is not a directory",
                dest_dir.display()
            )));
        }
        fs::create_dir_all(dest_dir).map_err(|e| Error::io_path(dest_dir, e))?;
        Some(
            dest_dir
                .canonicalize()
                .map_err(|e| Error::io_path(dest_dir, e))?,
        )
    } else {
        None
    };

    let mut reader =
        ArchiveReader::open(archive, Password::empty()).map_err(|e| sz_corrupt(archive, e))?;
    reader.set_thread_count(opts.threads.max(1));
    let excludes = crate::source::exclude_set(opts.exclude, opts.exclude_from)?;
    let progress = crate::progress::Progress::spinner_flags(opts.quiet, opts.verbose);

    let fail = RefCell::new(None::<Error>);
    let result = reader.for_each_entries(|entry, data| {
        if let Err(e) = handle_entry(
            entry,
            data,
            dest_canon.as_deref(),
            &opts,
            &excludes,
            &progress,
        ) {
            *fail.borrow_mut() = Some(e);
            return Err(sevenz_rust2::Error::Other("extract failed".into()));
        }
        Ok(true)
    });
    if let Some(e) = fail.into_inner() {
        return Err(e);
    }
    result.map_err(|e| sz_corrupt(archive, e))?;
    Ok(Outcome::Success)
}

fn handle_entry(
    entry: &ArchiveEntry,
    data: &mut dyn Read,
    dest_canon: Option<&Path>,
    opts: &ExtractOpts<'_>,
    excludes: &globset::GlobSet,
    progress: &crate::progress::Progress,
) -> Result<(), Error> {
    if entry.is_anti_item {
        return Ok(());
    }
    let stored = PathBuf::from(entry.name().replace('\\', "/"));
    let Some(stripped) = sanitize::strip_components(&stored, opts.strip_components) else {
        io::copy(data, &mut io::sink())?;
        return Ok(());
    };
    if crate::source::path_excluded(excludes, &stripped) {
        io::copy(data, &mut io::sink())?;
        return Ok(());
    }
    let rel = sanitize::sanitize_member(&stripped)?;
    if !opts.quiet && opts.verbose > 0 {
        if opts.verbose >= 2 {
            eprintln!("{}\t{}", entry.size, rel.display());
        } else {
            eprintln!("{}", rel.display());
        }
    }
    progress.set_message(rel.display().to_string());
    progress.inc(1);
    if !opts.write {
        io::copy(data, &mut io::sink())
            .map_err(|e| Error::corrupt(format!("{}: {e}", rel.display())))?;
        return Ok(());
    }
    let dest_canon = dest_canon.expect("dest when writing");
    let out = prepare_output_path(dest_canon, &rel)?;
    if entry.is_directory() {
        fs::create_dir_all(&out).map_err(|e| Error::io_path(&out, e))?;
        return Ok(());
    }
    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent).map_err(|e| Error::io_path(parent, e))?;
    }
    let mut file = File::create(&out).map_err(|e| Error::io_path(&out, e))?;
    io::copy(data, &mut file).map_err(|e| Error::io_path(&out, e))?;
    Ok(())
}

fn add_entry<W: Write + Seek>(
    writer: &mut ArchiveWriter<W>,
    job: &Job,
    entry: &SourceEntry,
    memory_cache: Option<&HashMap<PathBuf, Vec<u8>>>,
) -> Result<(), Error> {
    let name = sevenz_name(&entry.name)?;
    let meta = fs::symlink_metadata(&entry.src).map_err(|e| Error::io_path(&entry.src, e))?;
    if meta.is_symlink() && !job.dereference {
        return Err(Error::usage(
            "7z does not store symlinks (pass --dereference to store the target)",
        ));
    }
    let ae = ArchiveEntry::from_path(&entry.src, name);
    if meta.is_dir() {
        writer
            .push_archive_entry::<File>(ae, None)
            .map_err(|e| sz_io(&entry.src, e))?;
    } else if let Some(cache) = memory_cache {
        if let Some(data) = cache.get(&entry.src) {
            let cursor = io::Cursor::new(data.as_slice());
            writer
                .push_archive_entry(ae, Some(cursor))
                .map_err(|e| sz_io(&entry.src, e))?;
        } else {
            let file = File::open(&entry.src).map_err(|e| Error::io_path(&entry.src, e))?;
            writer
                .push_archive_entry(ae, Some(file))
                .map_err(|e| sz_io(&entry.src, e))?;
        }
    } else {
        let file = File::open(&entry.src).map_err(|e| Error::io_path(&entry.src, e))?;
        writer
            .push_archive_entry(ae, Some(file))
            .map_err(|e| sz_io(&entry.src, e))?;
    }
    Ok(())
}

fn sevenz_name(path: &Path) -> Result<String, Error> {
    let s = path.to_str().ok_or_else(|| {
        Error::usage(format!(
            "{}: 7z entry names must be valid UTF-8",
            path.display()
        ))
    })?;
    Ok(s.replace('\\', "/"))
}

fn lzma2_method(job: &Job) -> Lzma2Options {
    let level = job.level.clamp(0, 9) as u32;
    if job.threads > 1 {
        Lzma2Options::from_level_mt(level, job.threads, MT_CHUNK)
    } else {
        Lzma2Options::from_level(level)
    }
}

fn sz_io(path: &Path, err: sevenz_rust2::Error) -> Error {
    Error::io_path(path, io::Error::other(err.to_string()))
}

fn sz_corrupt(path: &Path, err: sevenz_rust2::Error) -> Error {
    Error::corrupt(format!("{}: {err}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn zip_slip_dotdot_fails_closed() {
        let dir = tempdir().unwrap();
        let archive = dir.path().join("evil.7z");
        let mut writer = ArchiveWriter::create(&archive).unwrap();
        writer.set_encrypt_header(false);
        writer
            .push_archive_entry(
                ArchiveEntry::new_file("../../evil"),
                Some(io::Cursor::new(b"pwned\n")),
            )
            .unwrap();
        writer.finish().unwrap();

        let dest = dir.path().join("dest");
        fs::create_dir(&dest).unwrap();
        let err = extract_into(
            &archive,
            &dest,
            ExtractOpts {
                strip_components: 0,
                threads: 1,
                verbose: 0,
                quiet: true,
                exclude: &[],
                exclude_from: &[],
                write: true,
            },
        )
        .unwrap_err();
        match err {
            Error::UnsafePath { .. } => {}
            other => panic!("expected UnsafePath, got {other}"),
        }
        assert!(!dir.path().join("evil").exists());
        assert!(!dest.join("evil").exists());
    }
}
