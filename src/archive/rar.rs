//! Read-only RAR support.
//!
//! RAR *decompression* is implemented by RARLAB's unrar, vendored through
//! `unrar-ng`. RAR *compression* is proprietary and cannot be implemented by
//! anyone: the UnRAR licence forbids using its sources to re-create the
//! algorithm, and no third-party compressor exists. Creation is therefore
//! refused with a message that says so rather than a generic usage error.
//!
//! Member bytes are pulled out with `read()` and written through `xc`'s own
//! machinery — `sanitize`, `TreeTarget`, the conflict policy — rather than
//! letting unrar place files itself. That is deliberate: it keeps A2's staged
//! commit and A3's path-escape refusal in force for RAR exactly as for tar,
//! instead of trusting a foreign extractor with the destination.

use super::Outcome;
use super::extract::{IncomingKind, PreparedMember, TreeTarget, restore_metadata};
use super::sanitize;
use crate::error::Error;
use crate::plan::Job;
use crate::selection::Decision;
use std::collections::HashSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use unrar_ng::Archive;

fn rar_error(archive: &Path, error: impl std::fmt::Display) -> Error {
    Error::corrupt(format!("{}: {error}", archive.display()))
}

/// Member names as the archive declares them, normalized and checked.
///
/// RAR stores Windows-style separators, so the same normalization tar and zip
/// members get applies here before anything looks at the path.
pub(crate) fn members(archive: &Path) -> Result<Vec<(PathBuf, u64, bool)>, Error> {
    let opened = Archive::new(&archive)
        .open_for_listing()
        .map_err(|e| rar_error(archive, e))?;
    let mut out = Vec::new();
    for entry in opened {
        let entry = entry.map_err(|e| rar_error(archive, e))?;
        let stored = PathBuf::from(entry.filename.to_string_lossy().replace('\\', "/"));
        // U8: a `./` directory is the archive's own root — no member to
        // record. Anything else by that name is still refused.
        let is_dir = entry.is_directory();
        let name = match sanitize::normalize_member_or_root(&stored)? {
            sanitize::RootOrMember::Root if is_dir => continue,
            sanitize::RootOrMember::Root => {
                return Err(Error::unsafe_path(&stored, "empty path"));
            }
            sanitize::RootOrMember::Member(name) => name,
        };
        out.push((name, entry.unpacked_size, entry.is_directory()));
    }
    Ok(out)
}

/// A3: every member name is checked before any of them is written.
fn validate(archive: &Path) -> Result<HashSet<PathBuf>, Error> {
    let mut plan = sanitize::MemberPlan::new();
    let mut names = HashSet::new();
    for (name, _, _) in members(archive)? {
        plan.add(&name)?;
        names.insert(name);
    }
    Ok(names)
}

pub fn list(archive: &Path, job: &Job) -> Result<Outcome, Error> {
    let mut out = std::io::stdout().lock();
    let mut seen = HashSet::new();
    for (name, size, _) in members(archive)? {
        seen.insert(name.clone());
        if job.selection.decision(&name) != Decision::Include {
            continue;
        }
        if job.verbosity() >= 2 {
            writeln!(out, "{size}\t{}", name.display())?;
        } else {
            writeln!(out, "{}", name.display())?;
        }
    }
    job.selection.validate_exact_requests(&seen)?;
    Ok(Outcome::Success)
}

/// Decode every member and discard it, which is what verifying a RAR means:
/// unrar checks each member's CRC as it goes.
pub fn test_archive(archive: &Path, job: &Job) -> Result<Outcome, Error> {
    let names = validate(archive)?;
    job.selection.validate_exact_requests(&names)?;
    let mut opened = Archive::new(&archive)
        .open_for_processing()
        .map_err(|e| rar_error(archive, e))?;
    while let Some(header) = opened.read_header().map_err(|e| rar_error(archive, e))? {
        opened = if header.entry().is_file() {
            header.test().map_err(|e| rar_error(archive, e))?
        } else {
            header.skip().map_err(|e| rar_error(archive, e))?
        };
    }
    Ok(Outcome::Success)
}

/// Totals for `xc info`, taken from the headers without decoding anything.
pub fn inspect(archive: &Path) -> Result<(u64, u64, u64, u64), Error> {
    let mut files = 0;
    let mut dirs = 0;
    let mut logical = 0;
    let mut total = 0;
    for (_, size, is_dir) in members(archive)? {
        total += 1;
        if is_dir {
            dirs += 1;
        } else {
            files += 1;
            logical += size;
        }
    }
    Ok((total, files, dirs, logical))
}

pub fn extract(
    job: &Job,
    archive: &Path,
    dest_dir: &Path,
    summary: &mut super::ReadSummary,
) -> Result<Outcome, Error> {
    let mut target = TreeTarget::new(dest_dir, job.in_place)?;
    // A3: the whole member list is checked before the first byte is written,
    // so a hostile name late in the archive cannot leave a half-restored tree.
    let names = validate(archive)?;
    job.selection.validate_exact_requests(&names)?;

    let progress = crate::progress::Progress::spinner(job);
    let mut skipped = 0u32;
    let mut directories = Vec::new();
    let mut opened = Archive::new(&archive)
        .open_for_processing()
        .map_err(|e| rar_error(archive, e))?;

    while let Some(header) = opened.read_header().map_err(|e| rar_error(archive, e))? {
        let entry = header.entry();
        let stored = PathBuf::from(entry.filename.to_string_lossy().replace('\\', "/"));
        let is_dir = entry.is_directory();
        // U8: the archive's own root is nothing to restore (RAR carries no
        // portable directory metadata worth applying to the destination).
        let normalized = match sanitize::normalize_member_or_root(&stored)? {
            sanitize::RootOrMember::Root if is_dir => {
                opened = header.skip().map_err(|e| rar_error(archive, e))?;
                continue;
            }
            sanitize::RootOrMember::Root => {
                return Err(Error::unsafe_path(&stored, "empty path"));
            }
            sanitize::RootOrMember::Member(normalized) => normalized,
        };
        let size = entry.unpacked_size;

        let selected = job.selection.decision(&normalized) == Decision::Include;
        // U12: --no-junk pretends junk members are not in the archive.
        // Counted only once the member has been *selected*: a positive
        // `--only` that never asked for the junk must not report it as
        // skipped, or a clean restore of one file exits 2 over members
        // nobody wanted. An exact `--member` request for a junk name is
        // selected, so it still skips-and-counts as U12 decided.
        if selected && job.no_junk && crate::junk::is_junk(&normalized) {
            skipped += 1;
            opened = header.skip().map_err(|e| rar_error(archive, e))?;
            continue;
        }
        let rel = super::smart::apply_strip(&stored, &normalized, job.strip_components)?;
        let Some(rel) = rel.filter(|_| selected) else {
            opened = header.skip().map_err(|e| rar_error(archive, e))?;
            continue;
        };

        let incoming = if is_dir {
            IncomingKind::Directory
        } else {
            IncomingKind::File
        };
        let out = match target.prepare_member(&rel, incoming, None, job.conflict_policy)? {
            PreparedMember::Write(out) => out,
            PreparedMember::Skip { reason } => {
                eprintln!("xc: {}: {reason}", rel.display());
                skipped += 1;
                opened = header.skip().map_err(|e| rar_error(archive, e))?;
                continue;
            }
        };
        // U12: the default restore keeps junk and says what it kept.
        let junk_mask = crate::junk::kinds(&normalized);
        if junk_mask != 0 {
            summary.junk_restored += 1;
            summary.junk_kinds |= junk_mask;
        }

        progress.log_entry(job, rel.display(), Some(size));
        progress.set_message(rel.display());
        progress.entry_done();

        if is_dir {
            fs::create_dir_all(&out).map_err(|e| Error::io_path(&out, e))?;
            directories.push(super::extract::DirectoryMetadata {
                path: target.final_root().join(&rel),
                metadata: Default::default(),
            });
            opened = header.skip().map_err(|e| rar_error(archive, e))?;
            continue;
        }

        // `read` hands back the member's bytes rather than writing them, which
        // is what lets the destination path stay under xc's control.
        let (bytes, next) = header.read().map_err(|e| rar_error(archive, e))?;
        opened = next;
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent).map_err(|e| Error::io_path(parent, e))?;
        }
        let mut file = fs::File::create(&out).map_err(|e| Error::io_path(&out, e))?;
        file.write_all(&bytes)
            .map_err(|e| Error::io_path(&out, e))?;
        if restore_metadata(
            &out,
            &Default::default(),
            job.metadata,
            job.strict_metadata,
            false,
        )? {
            skipped += 1;
        }
    }

    if !job.in_place {
        target.commit()?;
    }
    if super::extract::apply_directory_metadata(
        &mut directories,
        job.metadata,
        job.strict_metadata,
    )? {
        skipped += 1;
    }
    Ok(if skipped > 0 {
        Outcome::Partial { skipped }
    } else {
        Outcome::Success
    })
}
