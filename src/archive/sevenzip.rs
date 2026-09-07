//! 7z container path. Not a stream codec — see plan.md §5.

use super::extract::{
    DirectoryMetadata, IncomingKind, PreparedMember, RestoreMetadata, TreeTarget,
    apply_directory_metadata, restore_metadata,
};
use super::sanitize;
use super::sevenz_pool;
use super::{NullSink, Outcome, OutputSummary, commit_temp, open_temp};
use crate::error::Error;
use crate::plan::{Job, Sink};
use crate::selection::{Decision, Selection};
use crate::source::{self, SourceEntry, WalkOptions};
use crate::stats::Phases;
use sevenz_rust2::encoder_options::{AesEncoderOptions, EncoderOptions, Lzma2Options};
use sevenz_rust2::{
    ArchiveEntry, ArchiveReader, ArchiveWriter, EncoderConfiguration, EncoderMethod, Password,
};
use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

const MT_CHUNK: u64 = 4 * 1024 * 1024;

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
    let password = job.password()?.map(|secret| Password::new(secret.as_str()));

    let memory_cache = job.memory_cache.as_deref();

    let is_null = job.sink == Sink::Null;
    let (outcome, output) = if is_null {
        let null_sink = NullSink::default();
        let mut writer =
            ArchiveWriter::new(progress.writer(null_sink)).map_err(|e| sz_io(dest, e))?;
        writer.set_encrypt_header(password.is_some());
        writer.set_content_methods(content_methods(job, password.as_ref()));

        let mut skipped = walked.skipped;
        reject_unapproved_partial(job, skipped)?;
        skipped += add_entries(
            &mut writer,
            job,
            &walked.entries,
            memory_cache,
            &progress,
            password.as_ref(),
        )? as u32;
        if let Some(manifest) = manifest.as_deref() {
            add_manifest_entry(&mut writer, manifest, dest)?;
        }
        if let Some(signature) = manifest_signature.as_deref() {
            add_signature_entry(&mut writer, signature, dest)?;
        }

        let null_sink = writer
            .finish()
            .map_err(|e| Error::io_path(dest, e))?
            .into_inner();
        let outcome = if skipped > 0 {
            Outcome::Partial { skipped }
        } else {
            Outcome::Success
        };
        (outcome, null_sink.finish())
    } else {
        let (temp_path, guard) = open_temp(dest)?;
        let file = File::create(&temp_path).map_err(|e| Error::io_path(&temp_path, e))?;
        let mut writer =
            ArchiveWriter::new(progress.writer(file)).map_err(|e| sz_io(&temp_path, e))?;
        writer.set_encrypt_header(password.is_some());
        writer.set_content_methods(content_methods(job, password.as_ref()));

        let mut skipped = walked.skipped;
        reject_unapproved_partial(job, skipped)?;
        skipped += add_entries(
            &mut writer,
            job,
            &walked.entries,
            memory_cache,
            &progress,
            password.as_ref(),
        )? as u32;
        if let Some(manifest) = manifest.as_deref() {
            add_manifest_entry(&mut writer, manifest, &temp_path)?;
        }
        if let Some(signature) = manifest_signature.as_deref() {
            add_signature_entry(&mut writer, signature, &temp_path)?;
        }

        let file = writer
            .finish()
            .map_err(|e| Error::io_path(&temp_path, e))?
            .into_inner();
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
    write: bool,
    conflict_policy: crate::plan::ConflictPolicy,
    in_place: bool,
    metadata: crate::plan::MetadataPolicy,
    strict_metadata: bool,
    selection: &'a Selection,
    password: Option<Password>,
    buf_size: usize,
    no_junk: bool,
}

pub fn extract(
    job: &Job,
    archive: &Path,
    dest_dir: &Path,
    summary: &mut super::ReadSummary,
) -> Result<Outcome, Error> {
    let password = job.password()?.map(|secret| Password::new(secret.as_str()));
    extract_into(
        archive,
        dest_dir,
        ExtractOpts {
            strip_components: job.strip_components,
            threads: job.threads,
            verbose: job.verbosity(),
            quiet: job.quiet,
            write: true,
            conflict_policy: job.conflict_policy,
            in_place: job.in_place,
            metadata: job.metadata,
            strict_metadata: job.strict_metadata,
            selection: &job.selection,
            password,
            buf_size: job.buf_size,
            no_junk: job.no_junk,
        },
        summary,
    )
}

pub fn list(archive: &Path, job: &Job) -> Result<Outcome, Error> {
    let password = job
        .password()?
        .map(|secret| Password::new(secret.as_str()))
        .unwrap_or_else(Password::empty);
    let reader = ArchiveReader::open(archive, password).map_err(|e| sz_password(archive, e))?;
    let members = validate_archive(&reader)?;
    job.selection.validate_exact_requests(&members)?;
    for entry in &reader.archive().files {
        if entry.is_anti_item {
            continue;
        }
        let path = match sanitize::normalize_member_or_root(Path::new(
            &entry.name().replace('\\', "/"),
        ))? {
            // U8: the archive's own root is not a line in the listing.
            sanitize::RootOrMember::Root if entry.is_directory() => continue,
            sanitize::RootOrMember::Root => {
                return Err(Error::unsafe_path(entry.name(), "empty path"));
            }
            sanitize::RootOrMember::Member(path) => path,
        };
        if job.selection.decision(&path) != Decision::Include {
            continue;
        }
        if job.verbosity() >= 2 {
            writeln!(io::stdout(), "{}\t{}", entry.size, path.display())?;
        } else {
            writeln!(io::stdout(), "{}", path.display())?;
        }
    }
    Ok(Outcome::Success)
}

pub fn test_archive(archive: &Path, job: &Job) -> Result<Outcome, Error> {
    let password = job.password()?.map(|secret| Password::new(secret.as_str()));
    verify_manifest(archive, password.clone(), job)?;
    extract_into(
        archive,
        Path::new("."),
        ExtractOpts {
            strip_components: 0,
            threads: job.threads,
            verbose: 0,
            quiet: true,
            write: false,
            conflict_policy: crate::plan::ConflictPolicy::KeepExisting,
            in_place: false,
            metadata: crate::plan::MetadataPolicy::default(),
            strict_metadata: false,
            selection: &job.selection,
            password,
            buf_size: job.buf_size,
            // Verification reads everything; junk is only dropped on write.
            no_junk: false,
        },
        &mut super::ReadSummary::default(),
    )
}

fn verify_manifest(archive: &Path, password: Option<Password>, job: &Job) -> Result<(), Error> {
    let password = password.unwrap_or_else(Password::empty);
    let mut reader = ArchiveReader::open(archive, password).map_err(|e| sz_password(archive, e))?;
    validate_archive(&reader)?;
    let manifest_bytes = RefCell::new(None::<Vec<u8>>);
    let signature_bytes = RefCell::new(None::<Vec<u8>>);
    let observed = RefCell::new(Vec::new());
    let failure = RefCell::new(None::<Error>);
    let result = reader.for_each_entries(|entry, data| {
        if entry.is_anti_item {
            return Ok(true);
        }
        let path =
            match sanitize::normalize_member_or_root(Path::new(&entry.name().replace('\\', "/"))) {
                // U8: the archive's own root is bookkeeping, not content.
                Ok(sanitize::RootOrMember::Root) if entry.is_directory() => {
                    let _ = io::copy(data, &mut io::sink());
                    return Ok(true);
                }
                Ok(sanitize::RootOrMember::Root) => {
                    *failure.borrow_mut() = Some(Error::unsafe_path(entry.name(), "empty path"));
                    return Err(sevenz_rust2::Error::Other(
                        "manifest path validation failed".into(),
                    ));
                }
                Ok(sanitize::RootOrMember::Member(path)) => path,
                Err(error) => {
                    *failure.borrow_mut() = Some(error);
                    return Err(sevenz_rust2::Error::Other(
                        "manifest path validation failed".into(),
                    ));
                }
            };
        let result = if path == Path::new(crate::manifest::MEMBER_NAME) {
            crate::manifest::read_member(data).map(|bytes| {
                *manifest_bytes.borrow_mut() = Some(bytes);
            })
        } else if path == Path::new(crate::manifest::SIGNATURE_MEMBER_NAME) {
            crate::manifest::read_member(data).map(|bytes| {
                *signature_bytes.borrow_mut() = Some(bytes);
            })
        } else if !entry.is_directory() {
            let mtime = entry
                .has_last_modified_date
                .then(|| SystemTime::from(entry.last_modified_date()))
                .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                .and_then(|duration| i64::try_from(duration.as_secs()).ok());
            crate::manifest::observed(&path.to_string_lossy(), entry.size, None, mtime, data)
                .map(|actual| observed.borrow_mut().push(actual))
        } else {
            io::copy(data, &mut io::sink())
                .map(|_| ())
                .map_err(|error| Error::corrupt(error.to_string()))
        };
        if let Err(error) = result {
            *failure.borrow_mut() = Some(error);
            return Err(sevenz_rust2::Error::Other(
                "manifest verification failed".into(),
            ));
        }
        Ok(true)
    });
    if let Some(error) = failure.into_inner() {
        return Err(error);
    }
    result.map_err(|error| sz_corrupt(archive, error))?;
    if let Some(manifest) = manifest_bytes.into_inner() {
        crate::manifest::verify(&manifest, observed.into_inner())?;
        crate::manifest::verify_signature(
            &manifest,
            signature_bytes.into_inner().as_deref(),
            job.manifest_public_key.as_deref(),
            job.require_signature,
        )?;
    } else if signature_bytes.into_inner().is_some() {
        return Err(Error::corrupt(
            "embedded manifest signature has no manifest",
        ));
    } else if job.require_signature || job.manifest_public_key.is_some() {
        return Err(Error::corrupt("required embedded manifest is missing"));
    }
    Ok(())
}

fn extract_into(
    archive: &Path,
    dest_dir: &Path,
    opts: ExtractOpts<'_>,
    summary: &mut super::ReadSummary,
) -> Result<Outcome, Error> {
    let mut target = opts
        .write
        .then(|| TreeTarget::new(dest_dir, opts.in_place))
        .transpose()?;

    let password = opts.password.clone().unwrap_or_else(Password::empty);
    let mut reader = ArchiveReader::open(archive, password).map_err(|e| sz_password(archive, e))?;
    reader.set_thread_count(opts.threads.max(1));
    let members = validate_archive(&reader)?;
    opts.selection.validate_exact_requests(&members)?;
    let progress = crate::progress::Progress::spinner_flags(opts.quiet, opts.verbose);

    let fail = RefCell::new(None::<Error>);
    let mut skipped = RefCell::new(0u32);
    let directories = RefCell::new(Vec::new());
    // One buffer for the whole restore; the callback is invoked per entry, so
    // it cannot own this itself.
    let copy_buf = RefCell::new(vec![0u8; opts.buf_size]);
    let result = reader.for_each_entries(|entry, data| {
        match handle_entry(
            entry,
            data,
            target.as_mut(),
            &opts,
            &progress,
            &mut directories.borrow_mut(),
            &mut copy_buf.borrow_mut(),
            &mut *summary,
        ) {
            Ok(true) => *skipped.borrow_mut() += 1,
            Ok(false) => {}
            Err(e) => {
                *fail.borrow_mut() = Some(e);
                return Err(sevenz_rust2::Error::Other("extract failed".into()));
            }
        }
        Ok(true)
    });
    if let Some(e) = fail.into_inner() {
        return Err(e);
    }
    result.map_err(|e| sz_corrupt(archive, e))?;
    if let Some(target) = target {
        target.commit()?;
        if apply_directory_metadata(
            &mut directories.into_inner(),
            opts.metadata,
            opts.strict_metadata,
        )? {
            *skipped.get_mut() += 1;
        }
    }
    let skipped = skipped.into_inner();
    if skipped > 0 {
        Ok(Outcome::Partial { skipped })
    } else {
        Ok(Outcome::Success)
    }
}

// One entry, one call: the eight arguments are the reader, the writer, and the
// six pieces of per-archive state a 7z member touches. Bundling them into a
// struct would add a type with one use.
#[allow(clippy::too_many_arguments)]
fn handle_entry(
    entry: &ArchiveEntry,
    data: &mut dyn Read,
    target: Option<&mut TreeTarget>,
    opts: &ExtractOpts<'_>,
    progress: &crate::progress::Progress,
    directories: &mut Vec<DirectoryMetadata>,
    buf: &mut [u8],
    summary: &mut super::ReadSummary,
) -> Result<bool, Error> {
    if entry.is_anti_item {
        return Ok(false);
    }
    let stored = PathBuf::from(entry.name().replace('\\', "/"));
    // U8: the archive's own root restores destination metadata when
    // writing, and is nothing to decode when verifying.
    let normalized = match sanitize::normalize_member_or_root(&stored)? {
        sanitize::RootOrMember::Root if entry.is_directory() => {
            // A4: mtime only (as it already was) and only when nothing is
            // stripped, matching the tar path.
            if opts.write && opts.strip_components == 0 {
                directories.push(DirectoryMetadata {
                    path: target
                        .as_ref()
                        .expect("target when writing")
                        .final_root()
                        .to_path_buf(),
                    metadata: RestoreMetadata {
                        mode: None,
                        modified: entry
                            .has_last_modified_date
                            .then(|| SystemTime::from(entry.last_modified_date())),
                        ..RestoreMetadata::default()
                    },
                });
            }
            io::copy(data, &mut io::sink())?;
            return Ok(false);
        }
        sanitize::RootOrMember::Root => {
            return Err(Error::unsafe_path(&stored, "empty path"));
        }
        sanitize::RootOrMember::Member(normalized) => normalized,
    };
    if opts.selection.decision(&normalized) != Decision::Include {
        io::copy(data, &mut io::sink())?;
        return Ok(false);
    }
    // U12: --no-junk pretends junk members are not in the archive.
    // Counted only once the member has been *selected*: a positive
    // `--only` that never asked for the junk must not report it as
    // skipped, or a clean restore of one file exits 2 over members
    // nobody wanted. An exact `--member` request for a junk name is
    // selected, so it still skips-and-counts as U12 decided.
    if opts.no_junk && crate::junk::is_junk(&normalized) {
        io::copy(data, &mut io::sink())?;
        return Ok(true);
    }
    let Some(rel) = super::smart::apply_strip(&stored, &normalized, opts.strip_components)? else {
        io::copy(data, &mut io::sink())?;
        return Ok(false);
    };
    if !opts.quiet && opts.verbose > 0 {
        if opts.verbose >= 2 {
            eprintln!("{}\t{}", entry.size, rel.display());
        } else {
            eprintln!("{}", rel.display());
        }
    }
    progress.set_message(rel.display());
    progress.inc(1);
    if !opts.write {
        io::copy(data, &mut io::sink())
            .map_err(|e| Error::corrupt(format!("{}: {e}", rel.display())))?;
        return Ok(false);
    }
    let incoming = if entry.is_directory() {
        IncomingKind::Directory
    } else {
        IncomingKind::File
    };
    let modified = entry
        .has_last_modified_date
        .then(|| SystemTime::from(entry.last_modified_date()));
    let metadata = RestoreMetadata {
        mode: None,
        modified,
        ..RestoreMetadata::default()
    };
    let target = target.expect("target when writing");
    let out = match target.prepare_member(&rel, incoming, modified, opts.conflict_policy)? {
        PreparedMember::Write(out) => out,
        PreparedMember::Skip { reason } => {
            eprintln!("xc: {}: {reason}", rel.display());
            io::copy(data, &mut io::sink())?;
            return Ok(true);
        }
    };
    // U12: the default restore keeps junk and says what it kept. The
    // pre-strip name carries the ancestry.
    let junk_mask = crate::junk::kinds(&normalized);
    if junk_mask != 0 {
        summary.junk_restored += 1;
        summary.junk_kinds |= junk_mask;
    }
    if entry.is_directory() {
        fs::create_dir_all(&out).map_err(|e| Error::io_path(&out, e))?;
        directories.push(DirectoryMetadata {
            path: target.final_root().join(&rel),
            metadata,
        });
        return Ok(false);
    }
    if let Some(parent) = out.parent() {
        fs::create_dir_all(parent).map_err(|e| Error::io_path(parent, e))?;
    }
    let mut file = File::create(&out).map_err(|e| Error::io_path(&out, e))?;
    super::extract::copy_member(data, &mut file, buf).map_err(|e| Error::io_path(&out, e))?;
    drop(file);
    restore_metadata(&out, &metadata, opts.metadata, opts.strict_metadata, false)
}

/// 7z publishes a complete member table before decoding, so validate that
/// table before invoking the streaming data callback that creates files.
pub(crate) fn validate_archive<R: Read + Seek>(
    reader: &ArchiveReader<R>,
) -> Result<HashSet<PathBuf>, Error> {
    let mut plan = sanitize::MemberPlan::new();
    let mut members = HashSet::new();
    for entry in &reader.archive().files {
        if entry.is_anti_item {
            continue;
        }
        let stored = PathBuf::from(entry.name().replace('\\', "/"));
        // U8: a `./` directory is the archive's own root — no member to
        // validate. Anything else by that name is still refused.
        let normalized = match sanitize::normalize_member_or_root(&stored)? {
            sanitize::RootOrMember::Root if entry.is_directory() => continue,
            sanitize::RootOrMember::Root => {
                return Err(Error::unsafe_path(&stored, "empty path"));
            }
            sanitize::RootOrMember::Member(normalized) => normalized,
        };
        plan.add(&normalized)?;
        members.insert(normalized);
    }
    Ok(members)
}

/// What the sequential half of adding an entry decided.
///
/// Everything here is cheap, order-dependent policy — snapshot verification,
/// xattr policy, link handling, `HardLinkTracker` state. Both the serial and
/// the parallel writer run exactly this, so the two paths cannot drift apart;
/// they differ only in how the member's bytes are then materialized.
enum EntryPlan {
    /// `--links` policy says to omit this member.
    Skipped,
    /// Metadata-only member.
    Directory { archive_entry: ArchiveEntry },
    /// A symlink stored as its target's contents, already spooled.
    Dereferenced {
        archive_entry: ArchiveEntry,
        spool: File,
    },
    /// A regular file, to be read from `entry.src`.
    Regular {
        archive_entry: ArchiveEntry,
        size: u64,
    },
}

fn plan_entry(
    job: &Job,
    entry: &SourceEntry,
    tracker: &mut crate::links::HardLinkTracker,
) -> Result<(EntryPlan, bool), Error> {
    entry.snapshot.verify(&entry.src)?;
    let attrs = if job.store_xattrs {
        super::attrs::collect(&entry.src, job.dereference)?
    } else {
        super::attrs::ExtendedAttrs::default()
    };
    let dropped =
        if let Some(reason) = super::attrs::drop_reason(&attrs, "7z", job.strict_metadata)? {
            eprintln!("xc: {}: {reason}", entry.src.display());
            true
        } else {
            false
        };
    let name = sevenz_name(&entry.name)?;
    let meta = fs::symlink_metadata(&entry.src).map_err(|e| Error::io_path(&entry.src, e))?;
    // 7z has no native link representation: symlinks and hard links follow the
    // explicit `--links` policy (A11).
    let link_action = if meta.is_symlink() && !job.dereference {
        Some(crate::links::decide(
            job.links,
            crate::links::NativeLinks::SEVEN_Z,
            crate::links::LinkKind::Symlink,
        ))
    } else if !job.dereference && meta.is_file() && crate::links::link_count(&meta) > 1 {
        if tracker.remember(&meta, &entry.name).is_some() {
            Some(crate::links::decide(
                job.links,
                crate::links::NativeLinks::SEVEN_Z,
                crate::links::LinkKind::HardLink,
            ))
        } else {
            None
        }
    } else {
        None
    };
    match link_action {
        Some(crate::links::LinkAction::Skip) => return Ok((EntryPlan::Skipped, dropped)),
        Some(crate::links::LinkAction::Fail(message)) => {
            return Err(Error::usage(format!("{}: {message}", entry.src.display())));
        }
        Some(crate::links::LinkAction::Dereference) if meta.is_symlink() => {
            let archive_entry = ArchiveEntry::from_path(&entry.src, name);
            let spool = crate::links::spool_dereferenced(&entry.src)?;
            return Ok((
                EntryPlan::Dereferenced {
                    archive_entry,
                    spool,
                },
                dropped,
            ));
        }
        Some(crate::links::LinkAction::Native) | Some(crate::links::LinkAction::Dereference) => {
            // Hard-link dereference stores the content again via the regular
            // file path below.
        }
        None => {}
    }
    let archive_entry = ArchiveEntry::from_path(&entry.src, name);
    if meta.is_dir() {
        Ok((EntryPlan::Directory { archive_entry }, dropped))
    } else {
        Ok((
            EntryPlan::Regular {
                archive_entry,
                size: if meta.is_file() { meta.len() } else { 0 },
            },
            dropped,
        ))
    }
}

fn add_entry<W: Write + Seek>(
    writer: &mut ArchiveWriter<W>,
    job: &Job,
    entry: &SourceEntry,
    tracker: &mut crate::links::HardLinkTracker,
    memory_cache: Option<&HashMap<PathBuf, Vec<u8>>>,
    progress: &crate::progress::Progress,
) -> Result<AddEntryOutcome, Error> {
    let (plan, dropped) = plan_entry(job, entry, tracker)?;
    match plan {
        EntryPlan::Skipped => return Ok(AddEntryOutcome::Skipped),
        EntryPlan::Directory { archive_entry } => {
            writer
                .push_archive_entry::<File>(archive_entry, None)
                .map_err(|e| sz_io(&entry.src, e))?;
        }
        EntryPlan::Dereferenced {
            archive_entry,
            spool,
        } => {
            writer
                .push_archive_entry(archive_entry, Some(progress.reader(spool)))
                .map_err(|e| sz_io(&entry.src, e))?;
        }
        EntryPlan::Regular { archive_entry, .. } => {
            if let Some(cache) = memory_cache {
                if let Some(data) = cache.get(&entry.src) {
                    let cursor = io::Cursor::new(data.as_slice());
                    writer
                        .push_archive_entry(archive_entry, Some(progress.reader(cursor)))
                        .map_err(|e| sz_io(&entry.src, e))?;
                } else {
                    let file = File::open(&entry.src).map_err(|e| Error::io_path(&entry.src, e))?;
                    writer
                        .push_archive_entry(archive_entry, Some(progress.reader(file)))
                        .map_err(|e| sz_io(&entry.src, e))?;
                }
            } else {
                let file = source::spool_regular_file(&entry.src, &entry.snapshot)?;
                writer
                    .push_archive_entry(archive_entry, Some(progress.reader(file)))
                    .map_err(|e| sz_io(&entry.src, e))?;
            }
        }
    }
    entry.snapshot.verify(&entry.src)?;
    Ok(AddEntryOutcome::Written { dropped })
}

enum AddEntryOutcome {
    Written { dropped: bool },
    Skipped,
}

fn add_entries<W: Write + Seek>(
    writer: &mut ArchiveWriter<W>,
    job: &Job,
    entries: &[SourceEntry],
    memory_cache: Option<&HashMap<PathBuf, Vec<u8>>>,
    progress: &crate::progress::Progress,
    password: Option<&Password>,
) -> Result<usize, Error> {
    if job.threads <= 1 {
        return add_entries_serial(writer, job, entries, memory_cache, progress);
    }
    add_entries_parallel(writer, job, entries, memory_cache, progress, password)
}

fn add_entries_serial<W: Write + Seek>(
    writer: &mut ArchiveWriter<W>,
    job: &Job,
    entries: &[SourceEntry],
    memory_cache: Option<&HashMap<PathBuf, Vec<u8>>>,
    progress: &crate::progress::Progress,
) -> Result<usize, Error> {
    let mut skipped = 0;
    let mut tracker = crate::links::HardLinkTracker::new();
    for entry in entries {
        // E1-S5: per-entry cancellation. The error unwinds to the
        // `TempGuard` that removes the partial archive.
        if super::was_interrupted() {
            return Err(Error::Interrupted);
        }
        log_entry(job, entry, progress);
        match add_entry(writer, job, entry, &mut tracker, memory_cache, progress) {
            Ok(AddEntryOutcome::Written { dropped }) => {
                if dropped {
                    skipped += 1;
                }
            }
            Ok(AddEntryOutcome::Skipped) => {
                skipped += 1;
            }
            Err(e) => {
                if !job.allow_partial {
                    return Err(e);
                }
                eprintln!("xc: {}: {e}", entry.src.display());
                skipped += 1;
            }
        }
    }
    Ok(skipped)
}

/// Compress independent members on a worker pool while the writer stays on
/// this thread.
///
/// Every policy decision still happens here, in walk order, via `plan_entry`;
/// only the compression of a member's bytes moves off-thread, and results are
/// appended in submission order. That makes the archive byte-identical to the
/// serial path.
///
/// A member that a worker reads is re-verified against its walk snapshot after
/// the final read, so a source that changes mid-archive still fails closed
/// (A7) — which is why this needs no `--allow-partial` gate.
fn add_entries_parallel<W: Write + Seek>(
    writer: &mut ArchiveWriter<W>,
    job: &Job,
    entries: &[SourceEntry],
    memory_cache: Option<&HashMap<PathBuf, Vec<u8>>>,
    progress: &crate::progress::Progress,
    password: Option<&Password>,
) -> Result<usize, Error> {
    use sevenz_pool::{BlockJob, BlockPool, Item, Ready};

    let mut skipped = 0usize;
    let mut tracker = crate::links::HardLinkTracker::new();
    // Independent blocks are the outer parallelism; codec-level threading is
    // left off so the two do not nest into threads^2 workers.
    let methods = std::sync::Arc::new(content_methods_single_threaded(job, password));
    let mut pool = BlockPool::new(job.threads, methods);
    let mut ready: Vec<Result<Ready, Error>> = Vec::new();

    for entry in entries {
        // E1-S5: per-entry cancellation. The error unwinds to the
        // `TempGuard` that removes the partial archive.
        if super::was_interrupted() {
            return Err(Error::Interrupted);
        }
        log_entry(job, entry, progress);
        let (plan, dropped) = match plan_entry(job, entry, &mut tracker) {
            Ok(planned) => planned,
            Err(e) => {
                if !job.allow_partial {
                    return Err(e);
                }
                eprintln!("xc: {}: {e}", entry.src.display());
                skipped += 1;
                continue;
            }
        };
        if dropped {
            skipped += 1;
        }

        let scheduled = match plan {
            EntryPlan::Skipped => {
                skipped += 1;
                Ok(())
            }
            EntryPlan::Directory { archive_entry } => {
                pool.push(Item::Empty(archive_entry), &mut ready)
            }
            EntryPlan::Dereferenced {
                archive_entry,
                spool,
            } => {
                let size = spool.metadata().map(|m| m.len()).unwrap_or(0);
                pool.push(
                    Item::Block(Box::new(BlockJob {
                        entry: archive_entry,
                        source: Box::new(progress.reader(spool)),
                        size_hint: size,
                        verify: Some((entry.src.clone(), entry.snapshot.clone())),
                    })),
                    &mut ready,
                )
            }
            EntryPlan::Regular {
                archive_entry,
                size,
            } if size > LARGE_ENTRY_BYTES => {
                // Too large to hold in memory as a prepared block. Drain the
                // pipeline so order is preserved, flush what it produced, then
                // stream this member straight into the writer, where LZMA2's
                // own worker pool supplies the parallelism instead.
                pool.barrier(&mut ready)
                    .and_then(|()| flush_ready(writer, job, &mut ready, &mut skipped))
                    .and_then(|()| {
                        stream_large_entry(writer, entry, archive_entry, memory_cache, progress)
                    })
            }
            EntryPlan::Regular {
                archive_entry,
                size,
            } => match open_entry_source(entry, memory_cache) {
                Ok(source) => pool.push(
                    Item::Block(Box::new(BlockJob {
                        entry: archive_entry,
                        source: Box::new(progress.reader(source)),
                        size_hint: size,
                        verify: Some((entry.src.clone(), entry.snapshot.clone())),
                    })),
                    &mut ready,
                ),
                Err(e) => Err(e),
            },
        };

        if let Err(e) = scheduled {
            if !job.allow_partial {
                return Err(e);
            }
            eprintln!("xc: {}: {e}", entry.src.display());
            skipped += 1;
            continue;
        }

        flush_ready(writer, job, &mut ready, &mut skipped)?;
    }

    pool.finish(&mut ready)?;
    flush_ready(writer, job, &mut ready, &mut skipped)?;
    Ok(skipped)
}

/// Append finished members in archive order, applying `--allow-partial` to
/// members whose preparation failed.
fn flush_ready<W: Write + Seek>(
    writer: &mut ArchiveWriter<W>,
    job: &Job,
    ready: &mut Vec<Result<sevenz_pool::Ready, Error>>,
    skipped: &mut usize,
) -> Result<(), Error> {
    for item in ready.drain(..) {
        match item {
            Ok(sevenz_pool::Ready::Empty(archive_entry)) => {
                writer
                    .push_archive_entry::<File>(archive_entry, None)
                    .map_err(|e| Error::io_path("7z entry", io::Error::other(e.to_string())))?;
            }
            Ok(sevenz_pool::Ready::Block(block)) => {
                writer
                    .push_prepared_block(*block)
                    .map_err(|e| Error::io_path("7z entry", io::Error::other(e.to_string())))?;
            }
            Err(e) => {
                if !job.allow_partial {
                    return Err(e);
                }
                eprintln!("xc: {e}");
                *skipped += 1;
            }
        }
    }
    Ok(())
}

/// Source bytes above which a member keeps the streaming path. A prepared
/// block is held in memory until it is appended, so very large members are not
/// worth buffering.
const LARGE_ENTRY_BYTES: u64 = 64 * 1024 * 1024;

fn open_entry_source(
    entry: &SourceEntry,
    memory_cache: Option<&HashMap<PathBuf, Vec<u8>>>,
) -> Result<Box<dyn Read + Send + 'static>, Error> {
    if let Some(cache) = memory_cache
        && let Some(data) = cache.get(&entry.src)
    {
        return Ok(Box::new(io::Cursor::new(data.clone())));
    }
    let file = File::open(&entry.src).map_err(|e| Error::io_path(&entry.src, e))?;
    Ok(Box::new(file))
}

fn stream_large_entry<W: Write + Seek>(
    writer: &mut ArchiveWriter<W>,
    entry: &SourceEntry,
    archive_entry: ArchiveEntry,
    memory_cache: Option<&HashMap<PathBuf, Vec<u8>>>,
    progress: &crate::progress::Progress,
) -> Result<(), Error> {
    if let Some(cache) = memory_cache
        && let Some(data) = cache.get(&entry.src)
    {
        let cursor = io::Cursor::new(data.as_slice());
        writer
            .push_archive_entry(archive_entry, Some(progress.reader(cursor)))
            .map_err(|e| sz_io(&entry.src, e))?;
    } else {
        let file = source::spool_regular_file(&entry.src, &entry.snapshot)?;
        writer
            .push_archive_entry(archive_entry, Some(progress.reader(file)))
            .map_err(|e| sz_io(&entry.src, e))?;
    }
    entry.snapshot.verify(&entry.src)?;
    Ok(())
}

fn log_entry(job: &Job, entry: &SourceEntry, progress: &crate::progress::Progress) {
    let size = fs::symlink_metadata(&entry.src).ok().map(|metadata| {
        if metadata.is_file() {
            metadata.len()
        } else {
            0
        }
    });
    progress.log_entry(job, entry.name.display(), size);
    progress.set_message(entry.name.display());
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

/// Build the coder chain for a content block.
///
/// Order is significant and counter-intuitive: `ArchiveWriter::create_writer`
/// wraps the method list starting from the output stream, so `methods[0]` is
/// the coder *closest to the packed bytes* and the last entry is the outermost
/// writer, the one that sees the raw member data first. Encryption must
/// therefore come first in the vec and compression last, so the data flows
/// raw -> LZMA2 -> AES -> disk. Listing LZMA2 first makes it compress
/// ciphertext, which is incompressible: the archive still round-trips, and
/// even declares `LZMA2 7zAES`, but it comes out the size of the input.
fn content_methods_with(
    lzma2: Lzma2Options,
    password: Option<&Password>,
) -> Vec<EncoderConfiguration> {
    let mut methods = Vec::with_capacity(2);
    if let Some(password) = password {
        methods.push(
            EncoderConfiguration::new(EncoderMethod::AES256_SHA256).with_options(
                EncoderOptions::Aes(AesEncoderOptions::new(password.clone())),
            ),
        );
    }
    methods.push(lzma2.into());
    methods
}

fn content_methods(job: &Job, password: Option<&Password>) -> Vec<EncoderConfiguration> {
    content_methods_with(lzma2_method(job), password)
}

/// The same method chain the writer uses, with LZMA2's own worker pool turned
/// off. Independent blocks are already the outer parallelism; letting the
/// codec thread as well would square the worker count.
fn content_methods_single_threaded(
    job: &Job,
    password: Option<&Password>,
) -> Vec<EncoderConfiguration> {
    content_methods_with(
        Lzma2Options::from_level(job.level.clamp(0, 9) as u32),
        password,
    )
}

fn add_manifest_entry<W: Write + Seek>(
    writer: &mut ArchiveWriter<W>,
    manifest: &[u8],
    path: &Path,
) -> Result<(), Error> {
    writer
        .push_archive_entry(
            ArchiveEntry::new_file(crate::manifest::MEMBER_NAME),
            Some(io::Cursor::new(manifest)),
        )
        .map_err(|e| sz_io(path, e))?;
    Ok(())
}

fn add_signature_entry<W: Write + Seek>(
    writer: &mut ArchiveWriter<W>,
    signature: &[u8],
    path: &Path,
) -> Result<(), Error> {
    writer
        .push_archive_entry(
            ArchiveEntry::new_file(crate::manifest::SIGNATURE_MEMBER_NAME),
            Some(io::Cursor::new(signature)),
        )
        .map_err(|e| sz_io(path, e))?;
    Ok(())
}

fn sz_io(path: &Path, err: sevenz_rust2::Error) -> Error {
    Error::io_path(path, io::Error::other(err.to_string()))
}

fn sz_corrupt(path: &Path, err: sevenz_rust2::Error) -> Error {
    Error::corrupt(format!("{}: {err}", path.display()))
}

pub(crate) fn sz_password(path: &Path, err: sevenz_rust2::Error) -> Error {
    match err {
        sevenz_rust2::Error::PasswordRequired => Error::usage(format!(
            "{}: password required; use --password-file, --password-env, --password-fd, or --password-prompt",
            path.display()
        )),
        sevenz_rust2::Error::MaybeBadPassword(_) => {
            Error::usage(format!("{}: invalid archive password", path.display()))
        }
        other => sz_corrupt(path, other),
    }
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
                ArchiveEntry::new_file("ok.txt"),
                Some(io::Cursor::new(b"would be staged\n")),
            )
            .unwrap();
        writer
            .push_archive_entry(
                ArchiveEntry::new_file("../../evil"),
                Some(io::Cursor::new(b"pwned\n")),
            )
            .unwrap();
        writer.finish().unwrap();

        let dest = dir.path().join("dest");
        fs::create_dir(&dest).unwrap();
        fs::write(dest.join("sentinel"), b"preserve me").unwrap();
        let err = extract_into(
            &archive,
            &dest,
            ExtractOpts {
                strip_components: 0,
                threads: 1,
                verbose: 0,
                quiet: true,
                write: true,
                conflict_policy: crate::plan::ConflictPolicy::KeepExisting,
                in_place: false,
                metadata: crate::plan::MetadataPolicy::default(),
                strict_metadata: false,
                selection: &Selection::from_cli(&[], &[], &[], false, &[], &[], false).unwrap(),
                password: None,
                buf_size: 1 << 20,
                no_junk: false,
            },
            &mut crate::archive::ReadSummary::default(),
        )
        .unwrap_err();
        match err {
            Error::UnsafePath { .. } => {}
            other => panic!("expected UnsafePath, got {other}"),
        }
        assert!(!dir.path().join("evil").exists());
        assert!(!dest.join("evil").exists());
        assert!(!dest.join("ok.txt").exists());
        assert_eq!(fs::read(dest.join("sentinel")).unwrap(), b"preserve me");
    }
}
