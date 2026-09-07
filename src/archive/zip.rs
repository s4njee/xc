//! Native ZIP container support. ZIP is seekable, so extraction reopens the
//! archive by path while sharing the same staging and conflict engine as tar
//! and 7z.

use super::extract::{
    DirectoryMetadata, IncomingKind, PreparedMember, RestoreMetadata, TreeTarget,
    apply_directory_metadata, restore_metadata,
};
use super::sanitize;
use super::{Outcome, OutputSummary, commit_temp, open_temp};
use crate::error::Error;
use crate::plan::{Job, Sink};
use crate::selection::Decision;
use crate::source::{self, SourceEntry, WalkOptions};
use crate::stats::Phases;
use ::zip::write::SimpleFileOptions;
use ::zip::{CompressionMethod, ZipArchive, ZipWriter};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

pub fn create(
    job: &Job,
    sources: &[PathBuf],
    dest: &Path,
    phases: Option<&mut Phases>,
    io_summary: Option<&mut Option<source::PackSummary>>,
) -> Result<(Outcome, OutputSummary), Error> {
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
        *slot = Some(source::summarize_walked(&walked));
    }
    let walk_dur = walk_start
        .map(|started| started.elapsed())
        .unwrap_or_default();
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
    let (outcome, output, write_dur) = if job.sink == Sink::Null {
        let mut writer = ZipWriter::new(progress.writer(super::NullSink::default()));
        let (error_skips, links_skipped, dropped) = write_entries(
            &mut writer,
            job,
            &walked.entries,
            manifest.as_deref(),
            manifest_signature.as_deref(),
            &progress,
        )?;
        let skipped = error_skips + walked.skipped;
        reject_unapproved_partial(job, skipped)?;
        let sink = writer.finish().map_err(|e| zip_io(dest, e))?.into_inner();
        (
            outcome_for(skipped + links_skipped + dropped),
            sink.finish(),
            Duration::default(),
        )
    } else {
        let (temp_path, guard) = open_temp(dest)?;
        let file = File::create(&temp_path).map_err(|e| Error::io_path(&temp_path, e))?;
        let mut writer = ZipWriter::new(progress.writer(file));
        let (error_skips, links_skipped, dropped) = write_entries(
            &mut writer,
            job,
            &walked.entries,
            manifest.as_deref(),
            manifest_signature.as_deref(),
            &progress,
        )?;
        let skipped = error_skips + walked.skipped;
        reject_unapproved_partial(job, skipped)?;
        let skipped = skipped + links_skipped + dropped;
        let file = writer
            .finish()
            .map_err(|e| zip_io(&temp_path, e))?
            .into_inner();
        file.sync_all().map_err(|e| Error::io_path(&temp_path, e))?;
        let bytes = file.metadata().map(|m| m.len()).unwrap_or(0);
        drop(file);
        let write_start = phased.then(Instant::now);
        commit_temp(&temp_path, dest, &guard)?;
        (
            outcome_for(skipped),
            OutputSummary {
                bytes,
                checksum_crc32: None,
            },
            write_start
                .map(|started| started.elapsed())
                .unwrap_or_default(),
        )
    };

    if let Some(phases) = phases {
        let encode = encode_start
            .map(|started| started.elapsed())
            .unwrap_or_default();
        phases.walk = walk_dur;
        phases.encode = encode;
        phases.read = encode;
        phases.write = write_dur;
    }
    Ok((outcome, output))
}

fn write_entries<W: Write + Seek>(
    writer: &mut ZipWriter<W>,
    job: &Job,
    entries: &[SourceEntry],
    manifest: Option<&[u8]>,
    manifest_signature: Option<&[u8]>,
    progress: &crate::progress::Progress,
) -> Result<(u32, u32, u32), Error> {
    let mut error_skips = 0;
    let mut links_skipped = 0;
    let mut dropped = 0;
    let mut tracker = crate::links::HardLinkTracker::new();
    for entry in entries {
        // E1-S5: per-entry cancellation. The error unwinds to the
        // `TempGuard` that removes the partial archive.
        if super::was_interrupted() {
            return Err(Error::Interrupted);
        }
        let size = fs::symlink_metadata(&entry.src).ok().map(|metadata| {
            if metadata.is_file() {
                metadata.len()
            } else {
                0
            }
        });
        progress.log_entry(job, entry.name.display(), size);
        progress.set_message(entry.name.display());
        match write_entry(writer, job, entry, &mut tracker, progress) {
            Ok(EntryResult::Written {
                dropped_metadata: true,
            }) => dropped += 1,
            Ok(EntryResult::Skipped) => links_skipped += 1,
            Ok(EntryResult::Written {
                dropped_metadata: false,
            }) => {}
            Err(error) => {
                if !job.allow_partial {
                    return Err(error);
                }
                eprintln!("xc: {}: {error}", entry.src.display());
                error_skips += 1;
            }
        }
    }
    if let Some(manifest) = manifest {
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Stored)
            .large_file(true)
            .unix_permissions(0o600);
        writer
            .start_file(crate::manifest::MEMBER_NAME, options)
            .map_err(|e| zip_io(Path::new(crate::manifest::MEMBER_NAME), e))?;
        writer
            .write_all(manifest)
            .map_err(|e| Error::io_path(crate::manifest::MEMBER_NAME, e))?;
    }
    if let Some(signature) = manifest_signature {
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Stored)
            .large_file(true)
            .unix_permissions(0o600);
        writer
            .start_file(crate::manifest::SIGNATURE_MEMBER_NAME, options)
            .map_err(|e| zip_io(Path::new(crate::manifest::SIGNATURE_MEMBER_NAME), e))?;
        writer
            .write_all(signature)
            .map_err(|e| Error::io_path(crate::manifest::SIGNATURE_MEMBER_NAME, e))?;
    }
    Ok((error_skips, links_skipped, dropped))
}

/// Result of archiving one source entry into a ZIP.
enum EntryResult {
    Written { dropped_metadata: bool },
    Skipped,
}

fn write_entry<W: Write + Seek>(
    writer: &mut ZipWriter<W>,
    job: &Job,
    entry: &SourceEntry,
    tracker: &mut crate::links::HardLinkTracker,
    progress: &crate::progress::Progress,
) -> Result<EntryResult, Error> {
    entry.snapshot.verify(&entry.src)?;
    let attrs = if job.store_xattrs {
        super::attrs::collect(&entry.src, job.dereference)?
    } else {
        super::attrs::ExtendedAttrs::default()
    };
    let dropped_metadata =
        if let Some(reason) = super::attrs::drop_reason(&attrs, "ZIP", job.strict_metadata)? {
            eprintln!("xc: {}: {reason}", entry.src.display());
            true
        } else {
            false
        };
    let name = zip_name(&entry.name)?;
    let meta = fs::symlink_metadata(&entry.src).map_err(|e| Error::io_path(&entry.src, e))?;
    let mut options = SimpleFileOptions::default()
        .compression_method(CompressionMethod::Deflated)
        .compression_level(Some(i64::from(job.level.clamp(0, 9))))
        // Enable ZIP64 per entry so a later 4 GiB file does not turn an
        // otherwise successful archive into a truncated one.
        .large_file(true)
        .unix_permissions(file_mode(&meta));
    if let Ok(modified) = meta.modified()
        && let Ok(modified) = ::zip::DateTime::try_from(time::OffsetDateTime::from(modified))
    {
        options = options.last_modified_time(modified);
    }
    if meta.is_dir() {
        writer
            .add_directory(name, options)
            .map_err(|e| zip_io(&entry.src, e))?;
        return Ok(EntryResult::Written { dropped_metadata });
    }
    if meta.file_type().is_symlink() && !job.dereference {
        // ZIP stores symlinks natively (A11).
        let target = fs::read_link(&entry.src).map_err(|e| Error::io_path(&entry.src, e))?;
        let target = target.to_str().ok_or_else(|| {
            Error::usage(format!(
                "{}: ZIP symlink targets must be valid UTF-8",
                entry.src.display()
            ))
        })?;
        writer
            .add_symlink(name, target, options)
            .map_err(|e| zip_io(&entry.src, e))?;
        entry.snapshot.verify(&entry.src)?;
        return Ok(EntryResult::Written { dropped_metadata });
    }
    // Regular file, or a symlink being dereferenced. ZIP has no hard-link
    // representation, so subsequent hard links are governed by `--links`.
    if !job.dereference
        && crate::links::link_count(&meta) > 1
        && let Some(_first) = tracker.remember(&meta, &entry.name)
    {
        match crate::links::decide(
            job.links,
            crate::links::NativeLinks::ZIP,
            crate::links::LinkKind::HardLink,
        ) {
            crate::links::LinkAction::Skip => return Ok(EntryResult::Skipped),
            crate::links::LinkAction::Fail(message) => {
                return Err(Error::usage(format!("{}: {message}", entry.src.display())));
            }
            // Dereference: fall through and store the content again.
            crate::links::LinkAction::Dereference | crate::links::LinkAction::Native => {}
        }
    }
    if !meta.is_file() && !meta.file_type().is_symlink() {
        return Err(Error::usage(format!(
            "{}: ZIP does not support special filesystem entries",
            entry.src.display()
        )));
    }
    let input = source::spool_regular_file(&entry.src, &entry.snapshot)?;
    writer
        .start_file(name, options)
        .map_err(|e| zip_io(&entry.src, e))?;
    let mut input = progress.reader(input);
    io::copy(&mut input, writer).map_err(|e| Error::io_path(&entry.src, e))?;
    entry.snapshot.verify(&entry.src)?;
    Ok(EntryResult::Written { dropped_metadata })
}

fn reject_unapproved_partial(job: &Job, skipped: u32) -> Result<(), Error> {
    if skipped > 0 && !job.allow_partial {
        return Err(Error::io_path(
            "source walk",
            io::Error::other("a source could not be archived"),
        ));
    }
    Ok(())
}

fn file_mode(meta: &fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode()
    }
    #[cfg(not(unix))]
    {
        if meta.is_dir() { 0o755 } else { 0o644 }
    }
}

fn outcome_for(skipped: u32) -> Outcome {
    if skipped > 0 {
        Outcome::Partial { skipped }
    } else {
        Outcome::Success
    }
}

pub fn extract(
    job: &Job,
    archive: &Path,
    dest_dir: &Path,
    summary: &mut super::ReadSummary,
) -> Result<Outcome, Error> {
    let password = job.password()?;
    let mut target = TreeTarget::new(dest_dir, job.in_place)?;
    let members = validate_archive(
        archive,
        target.final_root(),
        password.as_ref().map(|p| p.as_bytes()),
    )?;
    job.selection.validate_exact_requests(&members)?;
    let input = File::open(archive).map_err(|e| Error::io_path(archive, e))?;
    let mut reader = ZipArchive::new(input).map_err(|e| zip_error(archive, e))?;
    let progress = crate::progress::Progress::spinner(job);
    let mut skipped = 0;
    let mut directories = Vec::new();
    // See `extract::copy_member`: one buffer for the whole restore, sized by
    // `--buf-size` like every other stage.
    let mut copy_buf = vec![0u8; job.buf_size];

    for index in 0..reader.len() {
        let mut entry = zip_entry(&mut reader, index, password.as_ref().map(|p| p.as_bytes()))
            .map_err(|e| zip_error(archive, e))?;
        let stored = PathBuf::from(entry.name().replace('\\', "/"));
        // U8: the archive's own root restores destination metadata, not a
        // member. See the tar path for the file-named-`.` refusal.
        let is_dir = entry.is_dir();
        let normalized = match sanitize::normalize_member_or_root(&stored)? {
            sanitize::RootOrMember::Root if is_dir => {
                // A4: mtime only, and only when nothing is stripped — see
                // the tar path for why the root's mode is not the
                // archive's to set.
                if job.strip_components == 0 {
                    directories.push(DirectoryMetadata {
                        path: target.final_root().to_path_buf(),
                        metadata: RestoreMetadata {
                            mode: None,
                            ..zip_restore_metadata(entry.unix_mode(), entry.last_modified())
                        },
                    });
                }
                io::copy(&mut entry, &mut io::sink()).map_err(|e| zip_corrupt(archive, e))?;
                continue;
            }
            sanitize::RootOrMember::Root => {
                return Err(Error::unsafe_path(&stored, "empty path"));
            }
            sanitize::RootOrMember::Member(normalized) => normalized,
        };
        if job.selection.decision(&normalized) != Decision::Include {
            io::copy(&mut entry, &mut io::sink()).map_err(|e| zip_corrupt(archive, e))?;
            continue;
        }
        // U12: --no-junk pretends junk members are not in the archive.
        // Counted only once the member has been *selected*: a positive
        // `--only` that never asked for the junk must not report it as
        // skipped, or a clean restore of one file exits 2 over members
        // nobody wanted. An exact `--member` request for a junk name is
        // selected, so it still skips-and-counts as U12 decided.
        if job.no_junk && crate::junk::is_junk(&normalized) {
            io::copy(&mut entry, &mut io::sink()).map_err(|e| zip_corrupt(archive, e))?;
            skipped += 1;
            continue;
        }
        let Some(rel) = super::smart::apply_strip(&stored, &normalized, job.strip_components)?
        else {
            io::copy(&mut entry, &mut io::sink()).map_err(|e| zip_corrupt(archive, e))?;
            continue;
        };
        if job.verbosity() > 0 {
            if job.verbosity() >= 2 {
                eprintln!("{}\t{}", entry.size(), rel.display());
            } else {
                eprintln!("{}", rel.display());
            }
        }
        progress.set_message(rel.display());
        progress.inc(1);

        let incoming = if entry.is_dir() {
            IncomingKind::Directory
        } else if entry.is_symlink() {
            IncomingKind::Link
        } else {
            IncomingKind::File
        };
        let unix_mode = entry.unix_mode();
        let metadata = zip_restore_metadata(unix_mode, entry.last_modified());
        let symlink_target = if entry.is_symlink() {
            let mut target_name = String::new();
            entry
                .read_to_string(&mut target_name)
                .map_err(|e| zip_corrupt(archive, e))?;
            let parent = target
                .final_root()
                .join(rel.parent().unwrap_or(Path::new("")));
            let link_target = sanitize::normalize_link_target(Path::new(&target_name))?;
            sanitize::resolve_link_inside(target.final_root(), &parent, &link_target)?;
            Some(target_name)
        } else {
            None
        };
        let out =
            match target.prepare_member(&rel, incoming, metadata.modified, job.conflict_policy)? {
                PreparedMember::Write(out) => out,
                PreparedMember::Skip { reason } => {
                    eprintln!("xc: {}: {reason}", rel.display());
                    io::copy(&mut entry, &mut io::sink()).map_err(|e| zip_corrupt(archive, e))?;
                    skipped += 1;
                    continue;
                }
            };
        // U12: the default restore keeps junk and says what it kept. The
        // pre-strip name carries the ancestry.
        let junk_mask = crate::junk::kinds(&normalized);
        if junk_mask != 0 {
            summary.junk_restored += 1;
            summary.junk_kinds |= junk_mask;
        }
        if entry.is_dir() {
            fs::create_dir_all(&out).map_err(|e| Error::io_path(&out, e))?;
            directories.push(DirectoryMetadata {
                path: target.final_root().join(&rel),
                metadata,
            });
        } else if entry.is_symlink() {
            create_symlink(symlink_target.as_deref().expect("symlink target"), &out)?;
        } else {
            if let Some(parent) = out.parent() {
                fs::create_dir_all(parent).map_err(|e| Error::io_path(parent, e))?;
            }
            let mut file = File::create(&out).map_err(|e| Error::io_path(&out, e))?;
            super::extract::copy_member(&mut entry, &mut file, &mut copy_buf)
                .map_err(|e| Error::io_path(&out, e))?;
            if restore_metadata(&out, &metadata, job.metadata, job.strict_metadata, false)? {
                skipped += 1;
            }
        }
    }
    target.commit()?;
    if apply_directory_metadata(&mut directories, job.metadata, job.strict_metadata)? {
        skipped += 1;
    }
    Ok(outcome_for(skipped))
}

fn zip_restore_metadata(mode: Option<u32>, modified: Option<::zip::DateTime>) -> RestoreMetadata {
    let modified = modified
        .and_then(|time| time::OffsetDateTime::try_from(time).ok())
        .map(SystemTime::from);
    RestoreMetadata {
        mode,
        modified,
        ..RestoreMetadata::default()
    }
}

#[cfg(unix)]
fn create_symlink(target: &str, out: &Path) -> Result<(), Error> {
    use std::os::unix::fs::symlink;
    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent).map_err(|e| Error::io_path(parent, e))?;
    }
    symlink(target, out).map_err(|e| Error::io_path(out, e))
}

#[cfg(windows)]
fn create_symlink(target: &str, out: &Path) -> Result<(), Error> {
    use std::os::windows::fs::symlink_file;
    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent).map_err(|e| Error::io_path(parent, e))?;
    }
    symlink_file(target, out).map_err(|e| Error::io_path(out, e))
}

#[cfg(not(any(unix, windows)))]
fn create_symlink(_target: &str, out: &Path) -> Result<(), Error> {
    Err(Error::usage(format!(
        "{}: ZIP symlink extraction is not supported on this platform",
        out.display()
    )))
}

pub fn list(archive: &Path, job: &Job) -> Result<Outcome, Error> {
    let password = job.password()?;
    let input = File::open(archive).map_err(|e| Error::io_path(archive, e))?;
    let mut reader = ZipArchive::new(input).map_err(|e| zip_error(archive, e))?;
    let members = validate_archive(
        archive,
        Path::new("xc-validation-root"),
        password.as_ref().map(|p| p.as_bytes()),
    )?;
    job.selection.validate_exact_requests(&members)?;
    for index in 0..reader.len() {
        let entry = zip_entry(&mut reader, index, password.as_ref().map(|p| p.as_bytes()))
            .map_err(|e| zip_error(archive, e))?;
        let path = match sanitize::normalize_member_or_root(Path::new(
            &entry.name().replace('\\', "/"),
        ))? {
            // U8: the archive's own root is not a line in the listing.
            sanitize::RootOrMember::Root if entry.is_dir() => continue,
            sanitize::RootOrMember::Root => {
                return Err(Error::unsafe_path(Path::new(entry.name()), "empty path"));
            }
            sanitize::RootOrMember::Member(path) => path,
        };
        if job.selection.decision(&path) != Decision::Include {
            continue;
        }
        if job.verbosity() >= 2 {
            writeln!(io::stdout(), "{}\t{}", entry.size(), path.display())?;
        } else {
            writeln!(io::stdout(), "{}", path.display())?;
        }
    }
    Ok(Outcome::Success)
}

pub fn test_archive(archive: &Path, job: &Job) -> Result<Outcome, Error> {
    let password = job.password()?;
    let members = validate_archive(
        archive,
        Path::new("xc-validation-root"),
        password.as_ref().map(|p| p.as_bytes()),
    )?;
    job.selection.validate_exact_requests(&members)?;
    let input = File::open(archive).map_err(|e| Error::io_path(archive, e))?;
    let mut reader = ZipArchive::new(input).map_err(|e| zip_error(archive, e))?;
    let mut manifest_bytes = None;
    let mut signature_bytes = None;
    let mut observed = Vec::new();
    for index in 0..reader.len() {
        let mut entry = zip_entry(&mut reader, index, password.as_ref().map(|p| p.as_bytes()))
            .map_err(|e| zip_error(archive, e))?;
        let path = match sanitize::normalize_member_or_root(Path::new(
            &entry.name().replace('\\', "/"),
        ))? {
            // U8: the archive's own root is bookkeeping, not content.
            sanitize::RootOrMember::Root if entry.is_dir() => continue,
            sanitize::RootOrMember::Root => {
                return Err(Error::unsafe_path(Path::new(entry.name()), "empty path"));
            }
            sanitize::RootOrMember::Member(path) => path,
        };
        if path == Path::new(crate::manifest::MEMBER_NAME) {
            manifest_bytes = Some(crate::manifest::read_member(&mut entry)?);
        } else if path == Path::new(crate::manifest::SIGNATURE_MEMBER_NAME) {
            signature_bytes = Some(crate::manifest::read_member(&mut entry)?);
        } else if !entry.is_dir() && !entry.is_symlink() {
            let mtime = entry
                .last_modified()
                .and_then(|time| time::OffsetDateTime::try_from(time).ok())
                .map(|time| time.unix_timestamp());
            observed.push(crate::manifest::observed(
                &path.to_string_lossy(),
                entry.size(),
                entry.unix_mode(),
                mtime,
                &mut entry,
            )?);
        } else {
            io::copy(&mut entry, &mut io::sink()).map_err(|e| zip_corrupt(archive, e))?;
        }
    }
    if let Some(manifest) = manifest_bytes {
        crate::manifest::verify(&manifest, observed)?;
        crate::manifest::verify_signature(
            &manifest,
            signature_bytes.as_deref(),
            job.manifest_public_key.as_deref(),
            job.require_signature,
        )?;
    } else if job.require_signature || job.manifest_public_key.is_some() {
        return Err(Error::corrupt("required embedded manifest is missing"));
    }
    Ok(Outcome::Success)
}

/// ZIP is seekable, so validation reads its central directory (and symlink
/// payloads) in a complete first pass before extraction writes member data.
pub(crate) fn validate_archive(
    archive: &Path,
    root: &Path,
    password: Option<&[u8]>,
) -> Result<HashSet<PathBuf>, Error> {
    let input = File::open(archive).map_err(|e| Error::io_path(archive, e))?;
    let mut reader = ZipArchive::new(input).map_err(|e| zip_error(archive, e))?;
    let mut plan = sanitize::MemberPlan::new();
    let mut members = HashSet::new();
    for index in 0..reader.len() {
        let mut entry =
            zip_entry(&mut reader, index, password).map_err(|e| zip_error(archive, e))?;
        let stored = PathBuf::from(entry.name().replace('\\', "/"));
        // U8: a `./` directory is the archive's own root — no member to
        // validate. Anything else by that name is still refused.
        let rel = match sanitize::normalize_member_or_root(&stored)? {
            sanitize::RootOrMember::Root if entry.is_dir() => continue,
            sanitize::RootOrMember::Root => {
                return Err(Error::unsafe_path(&stored, "empty path"));
            }
            sanitize::RootOrMember::Member(rel) => rel,
        };
        plan.add(&rel)?;
        members.insert(rel.clone());
        if entry.is_symlink() {
            let mut target = String::new();
            entry
                .read_to_string(&mut target)
                .map_err(|e| zip_corrupt(archive, e))?;
            let parent = root.join(rel.parent().unwrap_or(Path::new("")));
            let target = sanitize::normalize_link_target(Path::new(&target))?;
            sanitize::resolve_link_inside(root, &parent, &target)?;
        }
    }
    Ok(members)
}

fn zip_entry<'a, R: Read + Seek>(
    reader: &'a mut ZipArchive<R>,
    index: usize,
    password: Option<&[u8]>,
) -> ::zip::result::ZipResult<::zip::read::ZipFile<'a, R>> {
    let encrypted = reader.by_index_raw(index)?.encrypted();
    if encrypted {
        match password {
            Some(password) => reader.by_index_decrypt(index, password),
            None => Err(::zip::result::ZipError::UnsupportedArchive(
                ::zip::result::ZipError::PASSWORD_REQUIRED,
            )),
        }
    } else {
        reader.by_index(index)
    }
}

fn zip_name(path: &Path) -> Result<String, Error> {
    path.to_str()
        .map(|name| name.replace('\\', "/"))
        .ok_or_else(|| {
            Error::usage(format!(
                "{}: ZIP entry names must be valid UTF-8",
                path.display()
            ))
        })
}

fn zip_io(path: &Path, error: ::zip::result::ZipError) -> Error {
    Error::io_path(path, io::Error::other(error.to_string()))
}

fn zip_corrupt(path: &Path, error: impl std::fmt::Display) -> Error {
    Error::corrupt(format!("{}: {error}", path.display()))
}

fn zip_error(path: &Path, error: ::zip::result::ZipError) -> Error {
    match error {
        ::zip::result::ZipError::UnsupportedArchive(reason) => {
            if reason == ::zip::result::ZipError::PASSWORD_REQUIRED {
                Error::usage(format!(
                    "{}: password required for encrypted ZIP",
                    path.display()
                ))
            } else {
                Error::usage(format!(
                    "{}: unsupported ZIP feature: {reason}",
                    path.display()
                ))
            }
        }
        ::zip::result::ZipError::InvalidPassword => {
            Error::usage(format!("{}: invalid ZIP password", path.display()))
        }
        ::zip::result::ZipError::FileNotFound => Error::io_path(
            path,
            io::Error::new(io::ErrorKind::NotFound, "ZIP member not found"),
        ),
        ::zip::result::ZipError::Io(error) => Error::io_path(path, error),
        ::zip::result::ZipError::InvalidArchive(reason) => {
            Error::corrupt(format!("{}: invalid ZIP archive: {reason}", path.display()))
        }
        other => Error::corrupt(format!("{}: invalid ZIP archive: {other}", path.display())),
    }
}
