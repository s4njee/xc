//! Reading archives back out: list, check, and unpack.
//!
//! # Staging, and what it guarantees on each platform
//!
//! A tree restore decodes into a `.xc-stage-*` sibling of the destination and
//! installs the members only once the whole archive has decoded, so a failure
//! or a Ctrl-C part way through leaves the destination as it was.
//!
//! On **unix** the install is done by descriptor: both trees are held open as
//! `DirStack`s and each member costs one `linkat` plus one `unlinkat` against
//! an already-open parent. `linkat` without `AT_SYMLINK_FOLLOW` refuses to
//! replace an existing name, so "the destination changed while the extraction
//! was staged" is decided by the kernel, atomically, and no component of the
//! path can be swapped for a symlink between the check and the write.
//!
//! On **Windows** the install is path-based (`TreeTransaction::commit_leaf`
//! off unix, and `move_staged_leaf`). There is no `openat` family and no
//! `O_NOFOLLOW`, so the same properties are approximated:
//!
//! - **Not following links** is `symlink_metadata` on each component before
//!   using it, refusing anything that is not a real directory
//!   (`ensure_directory`), plus `FILE_FLAG_OPEN_REPARSE_POINT` where a handle
//!   is opened (`open_for_metadata`).
//! - **Not clobbering** is an `exists()` probe before the move, because
//!   `rename` on Windows replaces silently where `linkat` refuses.
//! - **The move itself** is `rename`, falling back to hard-link-then-unlink
//!   and finally copy-then-unlink.
//!
//! Every one of those is a check-then-act rather than a single atomic
//! operation, so the Windows guarantee is honestly **best effort**: it holds
//! against ordinary interference and against the archive's own contents, and
//! it does not hold against another process racing the same destination
//! deliberately. Long paths need nothing extra — the destination is
//! canonicalised, which on Windows yields the `\\?\` extended-length form,
//! and every staged and final path is built by joining onto it.
//!
//! Ownership restoration is a no-op on Windows: there are no uid/gid to
//! restore, and `--preserve ownership` says so rather than pretending.

use super::open::{self, Opened};
use super::sanitize;
use super::{Outcome, ReadSummary, TempGuard, set_transaction_committing};
use crate::error::Error;
use crate::format::{Codec, Format};
use crate::plan::{ConflictPolicy, Job, Kind, MetadataPolicy};
use crate::selection::Decision;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use tempfile::TempDir;

#[cfg(unix)]
use std::ffi::CString;
use std::ffi::{OsStr, OsString};
#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;

/// What the caller was doing, so the suggested next command is one that helps.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ReadOp {
    Unpack,
    Check,
    List,
}

/// Phrases the codecs actually use when the input simply ran out.
///
/// None of them expose truncation as a distinguishable `io::ErrorKind`, so this
/// matches the wording instead. Verified against deliberately truncated `tar`,
/// `tar.zst`, `tar.gz`, `tar.xz` and `tar.bz2` archives -- five codecs, five
/// different sentences.
const TRUNCATION_MARKERS: &[&str] = &[
    "incomplete frame",                           // zstd
    "incomplete deflate stream",                  // gzip
    "premature eof",                              // xz
    "decompression not finished but eof reached", // bzip2
    "unexpected eof",                             // tar, and std's UnexpectedEof
];

/// Phrases that mean the bytes arrived but were wrong.
///
/// Collected by corrupting real archives at seven offsets across all five
/// codecs, not by reading the libraries' source. Two entries here were missed
/// on a first pass and found by the tests, so treat the list as evidence rather
/// than as complete: a phrasing that is not here keeps its original message,
/// which is the direction worth failing in.
const DAMAGE_MARKERS: &[&str] = &[
    "doesn't match checksum",   // zstd, mid-member
    "data corruption detected", // zstd, detected at a frame boundary
    "lzma data error",          // xz
    "corrupt deflate stream",   // gzip
    "bzip2: invalid data",      // bzip2
    "invalid header",           // tar
    "numeric field",            // tar, reading a mangled header
    "cksum",                    // tar
];

/// Longest detail kept from a library's message. `tar` builds diagnostics out
/// of raw header bytes, so a corrupt archive can otherwise produce a screenful.
const MAX_DETAIL: usize = 120;

/// Re-phrase a failure so it names the archive, says whether the file is
/// incomplete or damaged, and points at a command that helps.
///
/// Only failures whose wording identifies them as a decode failure are
/// rewritten. That is deliberately conservative: `unpack` also writes to the
/// destination, and a full disk or a refused directory must keep its own
/// message rather than be relabelled as a damaged archive. The cost is that an
/// unrecognized codec message keeps today's wording instead of gaining the
/// archive name -- the safe direction to be wrong in.
pub(crate) fn describe_read_failure(archive: &Path, op: ReadOp, error: Error) -> Error {
    // Rebuilt as the same variant it arrived as, so every exit code is exactly
    // what it was before this wording existed. The same truncation surfaces as
    // `Corrupt` from the format sniff (exit 4) and as `IoPath` from the codec
    // mid-stream (exit 3); that split is not this story's to change.
    let (detail, rewrap): (String, fn(String) -> Error) = match &error {
        Error::Corrupt(text) => (text.clone(), Error::Corrupt),
        Error::Decode(text) => (text.clone(), Error::Decode),
        Error::IoPath { path, source } => (format!("{path}: {source}"), Error::Decode),
        Error::Io(source) => (source.to_string(), Error::Decode),
        // Usage, conflict and unsafe-path errors already say what happened and
        // are not about the archive being unreadable.
        _ => return error,
    };
    let haystack = detail.to_ascii_lowercase();
    let truncated = TRUNCATION_MARKERS.iter().any(|m| haystack.contains(m));
    let damaged = !truncated && DAMAGE_MARKERS.iter().any(|m| haystack.contains(m));
    if !truncated && !damaged {
        return error;
    }

    // Some layers already prefix the archive path; the line names it once.
    let prefix = format!("{}: ", archive.display());
    let detail = detail.strip_prefix(&prefix).unwrap_or(&detail).to_string();
    let mut detail = crate::error::safe_message(&detail);
    if detail.chars().count() > MAX_DETAIL {
        detail = detail.chars().take(MAX_DETAIL).collect::<String>() + "…";
    }
    let quoted = crate::shell::quote(archive);
    let archive = archive.display();
    let cause = if truncated {
        "archive ends early"
    } else {
        "archive is damaged"
    };
    let advice = match (truncated, op) {
        (true, ReadOp::Check) => {
            "  the archive is incomplete; copy or download it again, then re-run `xc check`"
                .to_string()
        }
        (true, _) => format!(
            "  the archive is incomplete; if it is still being written, wait for that to finish\n  next: `xc check {quoted}` reports how much of it reads back"
        ),
        (false, ReadOp::Check) => {
            "  the bytes are wrong, not missing; this copy cannot be repaired -- fetch it again"
                .to_string()
        }
        (false, _) => format!(
            "  next: `xc check {quoted}` reports how much of it reads back before the damage"
        ),
    };
    rewrap(format!("{archive}: {cause} — {detail}\n{advice}"))
}

pub fn extract(job: &Job) -> Result<Outcome, Error> {
    extract_measured(job, &mut ReadSummary::default())
}

/// `extract`, but reporting what the restore pass saw so the caller can print a
/// receipt. Only the tar path fills `summary` in; the read-only compatibility
/// containers leave it at zero and get the terse receipt.
pub fn extract_measured(job: &Job, summary: &mut ReadSummary) -> Result<Outcome, Error> {
    let Kind::Extract { archive, dest_dir } = &job.kind else {
        return Err(Error::usage(
            "internal error: extract called without extract job",
        ));
    };
    chdir(job)?;
    if job.require_signature || job.manifest_public_key.is_some() {
        // Verify the complete archive before any extraction path is allowed to
        // commit staged output. The format-specific extract pass then decodes
        // the archive a second time for the actual restore.
        let _ = test_archive(job)?;
    }
    let hint = Some(Format {
        container: job.container,
        codec: job.codec,
    });
    let progress = crate::progress::Progress::spinner(job);
    let (format, opened) = open::open_measured(archive, hint, &progress)
        .map_err(|e| describe_read_failure(archive, ReadOp::Unpack, e))?;
    let outcome = match opened {
        Opened::Tar(reader, _volume) => extract_tar(reader, dest_dir, job, &progress, summary),
        Opened::Raw(reader, _volume) => extract_raw(reader, archive, dest_dir, format, job),
        Opened::SevenZ(spool) => {
            super::sevenzip::extract(job, spool.as_deref().unwrap_or(archive), dest_dir, summary)
        }
        Opened::Zip(spool) => {
            super::zip::extract(job, spool.as_deref().unwrap_or(archive), dest_dir, summary)
        }
        #[cfg(feature = "rar")]
        Opened::Rar(spool) => {
            super::rar::extract(job, spool.as_deref().unwrap_or(archive), dest_dir, summary)
        }
    };
    outcome.map_err(|e| describe_read_failure(archive, ReadOp::Unpack, e))
}

pub fn list(job: &Job) -> Result<Outcome, Error> {
    let archive = match &job.kind {
        Kind::List { archive } | Kind::Test { archive } | Kind::Extract { archive, .. } => archive,
        Kind::Create { .. } => {
            return Err(Error::usage("internal error: list called on create job"));
        }
    };
    chdir(job)?;
    let hint = Some(Format {
        container: job.container,
        codec: job.codec,
    });
    let (format, opened) =
        open::open(archive, hint).map_err(|e| describe_read_failure(archive, ReadOp::List, e))?;
    let outcome = match opened {
        Opened::Tar(reader, _volume) => list_tar(reader, job),
        Opened::Raw(_, _volume) => {
            writeln!(
                io::stdout(),
                "{}",
                raw_output_name(archive, format).display()
            )?;
            Ok(Outcome::Success)
        }
        Opened::SevenZ(spool) => super::sevenzip::list(spool.as_deref().unwrap_or(archive), job),
        Opened::Zip(spool) => super::zip::list(spool.as_deref().unwrap_or(archive), job),
        #[cfg(feature = "rar")]
        Opened::Rar(spool) => super::rar::list(spool.as_deref().unwrap_or(archive), job),
    };
    outcome.map_err(|e| describe_read_failure(archive, ReadOp::List, e))
}

pub fn test_archive(job: &Job) -> Result<Outcome, Error> {
    test_archive_measured(job, &mut ReadSummary::default())
}

/// `test_archive`, but reporting what the verification pass saw. See
/// [`extract_measured`] for which containers fill this in.
pub fn test_archive_measured(job: &Job, summary: &mut ReadSummary) -> Result<Outcome, Error> {
    let archive = match &job.kind {
        Kind::Test { archive } | Kind::List { archive } | Kind::Extract { archive, .. } => archive,
        Kind::Create { .. } => {
            return Err(Error::usage("internal error: test called on create job"));
        }
    };
    chdir(job)?;
    let hint = Some(Format {
        container: job.container,
        codec: job.codec,
    });
    let progress = crate::progress::Progress::spinner(job);
    let (format, opened) = open::open_measured(archive, hint, &progress)
        .map_err(|e| describe_read_failure(archive, ReadOp::Check, e))?;
    let outcome = match opened {
        Opened::Tar(reader, _volume) => test_tar(reader, job, summary),
        Opened::Raw(mut reader, _volume) => {
            io::copy(&mut reader, &mut io::sink())
                .map_err(|e| Error::corrupt(format!("{}: {e}", archive.display())))?;
            let _ = format;
            Ok(Outcome::Success)
        }
        Opened::SevenZ(spool) => {
            super::sevenzip::test_archive(spool.as_deref().unwrap_or(archive), job)
        }
        Opened::Zip(spool) => super::zip::test_archive(spool.as_deref().unwrap_or(archive), job),
        #[cfg(feature = "rar")]
        Opened::Rar(spool) => super::rar::test_archive(spool.as_deref().unwrap_or(archive), job),
    };
    outcome.map_err(|e| describe_read_failure(archive, ReadOp::Check, e))
}

/// Tar entries that describe the archive rather than name content.
///
/// A pax *global* header (`g`) is bookkeeping the way xc's own manifest is:
/// `git archive` writes one, and without this it was validated, listed,
/// counted, and restored as a file called `pax_global_header` — which also
/// gave the archive a phantom second top-level entry, so U9's smart
/// destination never applied to a `git archive` tarball. A per-file
/// extended header (`x`) is consumed by the tar reader itself, but it is
/// the same kind of thing and is skipped here for the same reason.
pub(crate) fn is_tar_metadata(ty: ::tar::EntryType) -> bool {
    matches!(
        ty,
        ::tar::EntryType::XGlobalHeader | ::tar::EntryType::XHeader
    )
}

fn chdir(job: &Job) -> Result<(), Error> {
    job.enter_directory()
}

/// Restore a tar archive in a single streaming pass.
///
/// A3 requires that nothing is materialized in the destination before the
/// archive is known to be safe. A staged restore gets that from A2: every
/// member is written into a temporary tree that is discarded whole if a later
/// member is rejected, so the destination is never touched by a bad archive.
/// Validation therefore runs inline, member by member, and no spooled copy of
/// the decoded tar is needed — which is what lets archives of any size be
/// restored, bounded by destination space rather than temporary space.
///
/// `--here` is the exception: it writes straight into the destination, where a
/// late rejection cannot be undone, so it validates the whole archive first.
/// That pass re-decodes the archive instead of spooling it.
fn extract_tar<R: Read>(
    reader: R,
    dest_dir: &Path,
    job: &Job,
    progress: &crate::progress::Progress,
    summary: &mut ReadSummary,
) -> Result<Outcome, Error> {
    // The tar crate reads a member as three separate calls -- 512-byte header,
    // data, padding -- so an unbuffered reader turns every member into three
    // tiny reads. GNU tar reads the stream in large records and slices members
    // out of the buffer; this does the same, and finally makes `--buf-size`
    // mean something on the restore side.
    let reader = io::BufReader::with_capacity(job.buf_size, reader);
    let mut target = TreeTarget::new(dest_dir, job.in_place)?;

    if job.in_place
        && let Some(total) = prevalidate_before_in_place(job, target.final_root())?
    {
        crate::interrupt::set_total(total as u64);
    }

    let mut validator = MemberValidator::new();
    let mut archive = ::tar::Archive::new(reader);
    // Metadata is applied by `restore_metadata` so xattrs/ACLs follow the
    // same policy engine as ZIP/7z and security labels are not restored
    // implicitly by the tar crate.
    archive.set_preserve_permissions(false);
    archive.set_preserve_mtime(false);
    archive.set_preserve_ownerships(false);
    // `apply_conflict_policy` owns all replacement decisions. Leaving tar's
    // automatic overwrite disabled makes an accidental missed policy check
    // fail rather than silently clobbering a destination path.
    archive.set_overwrite(false);

    let mut skipped = 0u32;
    let mut directories = Vec::new();
    let mut pending_hardlinks = Vec::new();
    // One buffer for the whole restore. Sizing it per member would allocate
    // once per file; this is the same buffer `--buf-size` gives every other
    // stage of the pipeline.
    let mut copy_buf = vec![0u8; job.buf_size];
    for entry in archive
        .entries()
        .map_err(|e| Error::corrupt(e.to_string()))?
    {
        let mut entry = entry.map_err(|e| Error::corrupt(e.to_string()))?;
        // E1-S5: the one cancellation check on the restore side. Returning
        // rather than breaking is what rolls the restore back: the staging
        // directory and its journal are removed by `TreeTarget`'s `Drop`,
        // which only runs when the transaction has not been committed.
        if super::was_interrupted() {
            return Err(Error::Interrupted);
        }
        if is_tar_metadata(entry.header().entry_type()) {
            continue;
        }
        let raw_path = path_from_bytes(&entry.path_bytes());
        let pax_sparse = pax_sparse_member(&mut entry)?;
        let member_rel = match &pax_sparse {
            Some(sparse) => sparse.name.clone(),
            None => raw_path,
        };
        // U8: `tar -cf x.tar .` stores the sourced directory itself as a
        // `./` member. A directory there is the destination root — its
        // metadata may land on the destination directory under the existing
        // policy, and nothing else happens. A file or link named `.` is
        // still refused, exactly as before.
        let entry_is_dir = entry.header().entry_type().is_dir();
        let normalized = match sanitize::normalize_member_or_root(&member_rel)? {
            // U8/A4: the destination root's *mode* is not the archive's to set.
            // The `./` entry describes the directory the caller pointed at (or
            // that xc derived), not a member inside it, and a hostile or merely
            // unlucky mode there — 0000 in the wild — locked the restore root,
            // and under `--here` the caller's own working directory. The mtime
            // is harmless and is the fidelity U8 asked for, so it still lands.
            // The strip gate stays: once components are stripped, the archive
            // root is no longer what the destination represents.
            sanitize::RootOrMember::Root if entry_is_dir => {
                if job.strip_components == 0 {
                    directories.push(DirectoryMetadata {
                        path: target.final_root().to_path_buf(),
                        metadata: RestoreMetadata {
                            mode: None,
                            ..tar_restore_metadata(&mut entry)
                        },
                    });
                }
                continue;
            }
            sanitize::RootOrMember::Root => {
                return Err(Error::unsafe_path(&member_rel, "empty path"));
            }
            sanitize::RootOrMember::Member(rel) => rel,
        };
        validator.accept(&entry, target.final_root(), &normalized)?;
        // The pre-strip name carries the ancestry (`__MACOSX/real.txt`),
        // which the stripped one may not.
        let junk_mask = crate::junk::kinds(&normalized);
        if job.selection.decision(&normalized) != Decision::Include {
            io::copy(&mut entry, &mut io::sink()).map_err(|e| Error::corrupt(e.to_string()))?;
            continue;
        }
        // U12: --no-junk pretends junk members are not in the archive.
        // Counted only once the member has been *selected*: a positive
        // `--only` that never asked for the junk must not report it as
        // skipped, or a clean restore of one file exits 2 over members
        // nobody wanted. An exact `--member` request for a junk name is
        // selected, so it still skips-and-counts as U12 decided.
        if job.no_junk && crate::junk::is_junk(&normalized) {
            skipped += 1;
            io::copy(&mut entry, &mut io::sink()).map_err(|e| Error::corrupt(e.to_string()))?;
            continue;
        }
        // A10: resolve sparse wrappers to the logical member name. Selection
        // was evaluated against the normalized pre-strip name. Stripping
        // shares one helper with the preview so the plan can never promise
        // what extraction will not do.
        let Some(rel) = super::smart::apply_strip(&member_rel, &normalized, job.strip_components)?
        else {
            // U9/A6: under the smart destination the folder that becomes the
            // destination is stripped away as a member, so `photos/` used to
            // come back with a default mode and today's mtime — the one
            // round trip the story is named for was the lossy one. It is a
            // real member the caller packed, so its metadata lands on the
            // directory it became. Only the smart rule does this: an
            // explicit `--strip-components` drops those entries outright,
            // as bsdtar does.
            if entry_is_dir && job.destination_rule == crate::cli::DestinationRule::SingleTopDir {
                directories.push(DirectoryMetadata {
                    path: target.final_root().to_path_buf(),
                    metadata: tar_restore_metadata(&mut entry),
                });
            }
            io::copy(&mut entry, &mut io::sink()).map_err(|e| Error::corrupt(e.to_string()))?;
            continue;
        };
        check_link_target(&entry, target.final_root(), &rel)?;
        let incoming = incoming_kind(entry.header().entry_type());
        if incoming != IncomingKind::File && pax_sparse.is_some() {
            return Err(Error::corrupt(format!(
                "{}: PAX sparse member is not a regular file",
                rel.display()
            )));
        }
        let metadata = tar_restore_metadata(&mut entry);
        let display_size = pax_sparse.as_ref().map_or(entry.size(), |s| s.realsize);
        let out =
            match target.prepare_member(&rel, incoming, tar_mtime(&entry), job.conflict_policy)? {
                PreparedMember::Write(out) => out,
                PreparedMember::Skip { reason } => {
                    // U6: `-q` prints only the interrupt line. A skip that races
                    // the signal must not add a second one.
                    if !super::was_interrupted() {
                        eprintln!("xc: {}: {reason}", rel.display());
                    }
                    // Counted apart from `skipped` so the receipt can name the
                    // policy that caused it: everything reaching here lost a
                    // conflict to something already on disk.
                    summary.kept += 1;
                    skipped += 1;
                    io::copy(&mut entry, &mut io::sink())
                        .map_err(|e| Error::corrupt(e.to_string()))?;
                    continue;
                }
            };
        progress.log_entry(job, rel.display(), Some(display_size));
        progress.set_message(rel.display());
        progress.entry_done();
        summary.entries += 1;
        summary.logical_bytes += display_size;
        // U12: the default restore keeps junk and says what it kept.
        if junk_mask != 0 {
            summary.junk_restored += 1;
            summary.junk_kinds |= junk_mask;
        }
        // U6: a separate counter from the progress one, which stops being
        // maintained when the display is off. An interrupt has to be
        // answerable at any verbosity.
        crate::interrupt::note_entry();
        let ty = entry.header().entry_type();
        if ty.is_hard_link() {
            // A11: hard-link targets may appear later in the archive, so the
            // link is staged first and materialized after every real file has
            // been written (like a symlink it carries no payload).
            let Some(bytes) = entry.link_name_bytes() else {
                return Err(Error::corrupt(format!(
                    "{}: hard link is missing a target",
                    rel.display()
                )));
            };
            let target_rel = sanitize::normalize_member(&path_from_bytes(&bytes))?;
            if let Some(parent) = out.parent() {
                fs::create_dir_all(parent).map_err(|e| Error::io_path(parent, e))?;
            }
            pending_hardlinks.push(PendingHardLink {
                path: out,
                target: target.write_root().join(target_rel),
                metadata,
            });
            continue;
        }
        let written =
            match materialize_tar_entry(&mut entry, &out, pax_sparse.as_ref(), &mut copy_buf) {
                Ok(written) => written,
                Err(e) => {
                    if super::was_interrupted() {
                        return Err(Error::Interrupted);
                    }
                    if job.in_place {
                        eprintln!("xc: {}: {e}", rel.display());
                        skipped += 1;
                        continue;
                    } else {
                        // `out` lives in the staging tree, which is discarded
                        // on failure -- naming it pointed the user at a path
                        // that no longer exists by the time they read the
                        // message. The member is the part they can act on.
                        return Err(Error::io_path(&rel, e));
                    }
                }
            };
        if incoming == IncomingKind::Directory {
            directories.push(DirectoryMetadata {
                path: target.final_root().join(&rel),
                metadata,
            });
        } else if restore_metadata_on(
            &out,
            written.as_ref(),
            &metadata,
            job.metadata,
            job.strict_metadata,
            // Hard links were diverted above, so a link here is a symlink.
            incoming == IncomingKind::Link,
        )? {
            skipped += 1;
        }
    }
    // A11: hard links are resolved after all their target members exist, so
    // forward-referencing archives restore correctly too. Runs before commit
    // so the staged paths are still valid in transactional mode.
    for pending in &pending_hardlinks {
        if let Err(e) = fs::hard_link(&pending.target, &pending.path) {
            return Err(Error::io_path(&pending.target, e));
        }
        if restore_metadata(
            &pending.path,
            &pending.metadata,
            job.metadata,
            job.strict_metadata,
            false,
        )? {
            skipped += 1;
        }
    }
    // The member set is only complete now, so exact `--member` requests are
    // confirmed here — still before commit, so a missing member discards the
    // staged tree rather than leaving a partial restore. The validated count
    // is also the receipt's denominator for a selective restore (U11).
    job.selection.validate_exact_requests(validator.members())?;
    summary.total = validator.members().len() as u64;
    if !job.in_place {
        target.commit()?;
    }
    if apply_directory_metadata(&mut directories, job.metadata, job.strict_metadata)? {
        skipped += 1;
    }
    if skipped > 0 {
        Ok(Outcome::Partial { skipped })
    } else {
        Ok(Outcome::Success)
    }
}

/// Metadata that can be safely restored for all current filesystem targets.
#[derive(Debug, Clone, Default)]
pub(crate) struct RestoreMetadata {
    pub mode: Option<u32>,
    pub modified: Option<SystemTime>,
    pub uid: Option<u64>,
    pub gid: Option<u64>,
    pub extended: super::attrs::ExtendedAttrs,
}

pub(crate) struct DirectoryMetadata {
    pub path: PathBuf,
    pub metadata: RestoreMetadata,
}

/// A tar hard-link member whose target may not have been materialized yet
/// (A11). Created after all regular members so forward references resolve.
struct PendingHardLink {
    /// Staged path where the link appears.
    path: PathBuf,
    /// Staged path of the target member within `write_root`.
    target: PathBuf,
    metadata: RestoreMetadata,
}

/// `is_symlink` is supplied by the caller rather than discovered here. Every
/// caller already knows the member's type from the archive header, and asking
/// the filesystem for it cost a `statx` per member -- one of the three that
/// restore was issuing for every file.
pub(crate) fn restore_metadata(
    path: &Path,
    metadata: &RestoreMetadata,
    policy: MetadataPolicy,
    strict: bool,
    is_symlink: bool,
) -> Result<bool, Error> {
    restore_metadata_on(path, None, metadata, policy, strict, is_symlink)
}

/// Apply a member's metadata, preferring an open descriptor for the parts that
/// can take one.
///
/// Mode and mtime are the two the caller pays for on every regular file, and
/// both have descriptor-based syscalls. Going through the path instead made
/// the kernel resolve the member's full path twice more, and `set_mtime` had
/// to reopen the file it had just finished writing -- an `openat` and a
/// `close` per member for a descriptor the caller was still holding.
///
/// Ownership and extended attributes stay path-based. Neither is on by
/// default, so neither is worth the extra surface here.
/// Open `path` only far enough to read or write its metadata.
///
/// On unix this is `File::open`, exactly as it always was. Windows refuses a
/// plain open on a directory (that needs `FILE_FLAG_BACKUP_SEMANTICS`) and
/// refuses `SetFileTime` on a handle that was not asked for
/// `FILE_WRITE_ATTRIBUTES`, so restoring a directory's mtime there needs both.
/// `FILE_FLAG_OPEN_REPARSE_POINT` keeps the open from traversing a symlink,
/// which is the closest Windows has to `O_NOFOLLOW`.
fn open_for_metadata(path: &Path) -> io::Result<File> {
    #[cfg(not(windows))]
    {
        File::open(path)
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_WRITE_ATTRIBUTES: u32 = 0x0100;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        fs::OpenOptions::new()
            .access_mode(FILE_WRITE_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)
    }
}

pub(crate) fn restore_metadata_on(
    path: &Path,
    file: Option<&File>,
    metadata: &RestoreMetadata,
    policy: MetadataPolicy,
    strict: bool,
    is_symlink: bool,
) -> Result<bool, Error> {
    // Mode is applied before the times, but the times need a descriptor and
    // `File::open` cannot get one once the mode says no. A member stored
    // with mode 0000 — a directory the caller really packed that way, or an
    // archive's own `./` root — therefore chmod'd itself out of reach and
    // the restore died with EACCES on the path it had just written. Opening
    // once up front keeps the ordering and survives any mode.
    let opened;
    let file = match file {
        Some(file) => Some(file),
        None if !is_symlink && (metadata.mode.is_some() || metadata.modified.is_some()) => {
            opened = open_for_metadata(path).ok();
            opened.as_ref()
        }
        None => None,
    };
    #[cfg(unix)]
    if policy.mode
        && !is_symlink
        && let Some(mode) = metadata.mode
    {
        use std::os::unix::fs::PermissionsExt;
        let permissions = fs::Permissions::from_mode(mode & 0o7777);
        match file {
            Some(file) => file
                .set_permissions(permissions)
                .map_err(|e| Error::io_path(path, e))?,
            None => fs::set_permissions(path, permissions).map_err(|e| Error::io_path(path, e))?,
        }
    }
    #[cfg(not(unix))]
    let _ = policy;

    if policy.ownership {
        restore_ownership(path, metadata.uid, metadata.gid, is_symlink)?;
    }
    // Extended attributes are set before the times: they move ctime, not
    // mtime, but keeping mtime last preserves the original ordering exactly.
    let dropped = super::attrs::apply(path, &metadata.extended, policy, strict)?;
    if policy.times
        && let Some(modified) = metadata.modified
    {
        match file {
            Some(file) if !is_symlink => file
                .set_times(fs::FileTimes::new().set_modified(modified))
                .map_err(|e| Error::io_path(path, e))?,
            _ => set_mtime(path, modified, is_symlink)?,
        }
    }
    Ok(dropped)
}

#[cfg(unix)]
fn restore_ownership(
    path: &Path,
    uid: Option<u64>,
    gid: Option<u64>,
    is_symlink: bool,
) -> Result<(), Error> {
    let (Some(uid), Some(gid)) = (uid, gid) else {
        return Ok(());
    };
    let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
        Error::io_path(
            path,
            io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"),
        )
    })?;
    // This is intentionally strict. An ownership restore was explicitly
    // requested, and silently continuing would misrepresent the result.
    let rc = if is_symlink {
        unsafe { libc::lchown(c_path.as_ptr(), uid as libc::uid_t, gid as libc::gid_t) }
    } else {
        unsafe { libc::chown(c_path.as_ptr(), uid as libc::uid_t, gid as libc::gid_t) }
    };
    if rc != 0 {
        return Err(Error::Io(io::Error::last_os_error()));
    }
    Ok(())
}

#[cfg(not(unix))]
fn restore_ownership(
    path: &Path,
    uid: Option<u64>,
    gid: Option<u64>,
    _is_symlink: bool,
) -> Result<(), Error> {
    if uid.is_some() || gid.is_some() {
        return Err(Error::usage(format!(
            "{}: ownership restoration is not supported on this platform",
            path.display()
        )));
    }
    Ok(())
}

fn set_mtime(path: &Path, modified: SystemTime, is_symlink: bool) -> Result<(), Error> {
    if is_symlink {
        #[cfg(unix)]
        {
            let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
                Error::io_path(
                    path,
                    io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"),
                )
            })?;
            let Ok(mtime) = modified.duration_since(SystemTime::UNIX_EPOCH) else {
                return Ok(());
            };
            let times = [
                libc::timespec {
                    tv_sec: 0,
                    tv_nsec: libc::UTIME_OMIT,
                },
                libc::timespec {
                    tv_sec: mtime.as_secs() as libc::time_t,
                    tv_nsec: mtime.subsec_nanos() as libc::c_long,
                },
            ];
            let rc = unsafe {
                libc::utimensat(
                    libc::AT_FDCWD,
                    c_path.as_ptr(),
                    times.as_ptr(),
                    libc::AT_SYMLINK_NOFOLLOW,
                )
            };
            if rc != 0 {
                return Err(Error::io_path(path, io::Error::last_os_error()));
            }
            return Ok(());
        }
        #[cfg(not(unix))]
        {
            return Ok(());
        }
    }
    // Reached only when the caller has no descriptor -- directories, hard
    // links, and the non-tar extractors. Regular tar members go through
    // `restore_metadata_on` with the descriptor they were just written to.
    let file = open_for_metadata(path).map_err(|e| Error::io_path(path, e))?;
    file.set_times(fs::FileTimes::new().set_modified(modified))
        .map_err(|e| Error::io_path(path, e))
}

pub(crate) fn apply_directory_metadata(
    directories: &mut [DirectoryMetadata],
    policy: MetadataPolicy,
    strict: bool,
) -> Result<bool, Error> {
    // Children are fully created before their parent mode/mtime is restored.
    directories.sort_by_key(|directory| std::cmp::Reverse(directory.path.components().count()));
    let mut dropped = false;
    for directory in directories {
        dropped |= restore_metadata(&directory.path, &directory.metadata, policy, strict, false)?;
    }
    Ok(dropped)
}

/// A libarchive/GNU-tar PAX sparse member (A10).
///
/// bsdtar stores sparse files as a regular member named `GNUSparseFile.0/<name>`
/// with `GNU.sparse.*` PAX records and (in the 1.0 layout this codebase reads)
/// an in-band decimal map followed by the packed data. GNU tar's
/// `--sparse-version 1.0` uses the same wrapper but puts the map in a
/// `GNU.sparse.map` PAX record instead of inline.
pub(crate) struct PaxSparseMember {
    /// Real member path from `GNU.sparse.name` (or the stripped wrapper name).
    pub(crate) name: PathBuf,
    /// Logical (restored) file size.
    pub(crate) realsize: u64,
    /// `Some` when the map comes from a `GNU.sparse.map` PAX record; `None`
    /// when the map is inline at the start of the member data.
    map_record: Option<String>,
}

/// Resolve a member to its real name when it is a PAX sparse wrapper.
///
/// Returns an error for a member that looks like a sparse wrapper (wrapper
/// name or any `GNU.sparse.*` record) but cannot be decoded, so an unsupported
/// or corrupt sparse archive fails instead of restoring junk.
pub(crate) fn pax_sparse_member<R: Read>(
    entry: &mut ::tar::Entry<'_, R>,
) -> Result<Option<PaxSparseMember>, Error> {
    let raw_name = path_from_bytes(&entry.path_bytes());

    let mut major: Option<&str> = None;
    let mut name: Option<PathBuf> = None;
    let mut realsize: Option<u64> = None;
    let mut map_record: Option<String> = None;
    let mut recognized = false;
    if let Ok(Some(extensions)) = entry.pax_extensions() {
        for ext in extensions {
            let ext = match ext {
                Ok(ext) => ext,
                Err(e) => {
                    return Err(Error::corrupt(format!(
                        "{}: malformed PAX sparse record: {e}",
                        raw_name.display()
                    )));
                }
            };
            let key = match ext.key() {
                Ok(key) => key,
                Err(e) => {
                    return Err(Error::corrupt(format!(
                        "{}: malformed PAX record key: {e}",
                        raw_name.display()
                    )));
                }
            };
            match key {
                "GNU.sparse.major"
                | "GNU.sparse.minor"
                | "GNU.sparse.numblocks"
                | "GNU.sparse.offset"
                | "GNU.sparse.numbytes" => {
                    recognized = true;
                    if key == "GNU.sparse.major" {
                        major = ext.value().ok();
                    }
                }
                "GNU.sparse.name" => {
                    recognized = true;
                    name = ext.value().ok().map(|v| path_from_bytes(v.as_bytes()));
                }
                "GNU.sparse.realsize" => {
                    recognized = true;
                    realsize = ext.value().ok().and_then(|v| v.parse().ok());
                }
                "GNU.sparse.map" => {
                    recognized = true;
                    map_record = ext.value().ok().map(|v| v.to_string());
                }
                _ => {}
            }
        }
    }

    if !recognized {
        // No GNU.sparse.* records: an ordinary member named
        // `GNUSparseFile.0/...` is just a file, not a sparse wrapper.
        return Ok(None);
    }

    // A wrapper must carry enough to reconstruct a map.
    if major != Some("1") || realsize.is_none() {
        return Err(Error::corrupt(format!(
            "{}: unsupported PAX sparse member (missing GNU.sparse.major=1 or GNU.sparse.realsize)",
            raw_name.display()
        )));
    }
    let name = name.unwrap_or_else(|| {
        let mut stripped = raw_name.clone();
        // Strip a GNUSparseFile.0/ wrapper prefix.
        if raw_name
            .components()
            .next()
            .is_some_and(|c| c.as_os_str() == "GNUSparseFile.0")
        {
            let mut p = PathBuf::new();
            for c in raw_name.components().skip(1) {
                p.push(c);
            }
            stripped = p;
        }
        stripped
    });
    Ok(Some(PaxSparseMember {
        name,
        realsize: realsize.expect("checked above"),
        map_record,
    }))
}

fn tar_restore_metadata<R: Read>(entry: &mut ::tar::Entry<'_, R>) -> RestoreMetadata {
    let mode = entry.header().mode().ok();
    let modified = tar_mtime(entry);
    let uid = entry.header().uid().ok();
    let gid = entry.header().gid().ok();
    let extended = match entry.pax_extensions() {
        Ok(Some(exts)) => super::attrs::parse_pax(exts),
        _ => super::attrs::ExtendedAttrs::default(),
    };
    RestoreMetadata {
        mode,
        modified,
        uid,
        gid,
        extended,
    }
}

/// Copy member data using the pipeline's configured buffer.
///
/// `io::copy` uses an 8 KiB stack buffer, so a 24 MB member cost roughly three
/// thousand `write` syscalls while every other stage of the pipeline was
/// already working in `--buf-size` units.
///
/// This reads straight into the caller's buffer and writes it out, which keeps
/// a single copy of each byte. Wrapping the file in a `BufWriter` -- the
/// obvious fix -- would have added a second: `io::copy` would still stage
/// every chunk through its own 8 KiB buffer on the way into the writer's.
pub(crate) fn copy_member<R: Read + ?Sized, W: Write>(
    reader: &mut R,
    writer: &mut W,
    buf: &mut [u8],
) -> io::Result<u64> {
    let mut total = 0;
    loop {
        let read = match reader.read(buf) {
            Ok(0) => return Ok(total),
            Ok(read) => read,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        writer.write_all(&buf[..read])?;
        total += read as u64;
    }
}

/// Write one member and return the descriptor it was written through, so the
/// caller can apply mode and mtime without resolving the path again. Members
/// with no descriptor of their own -- directories and symlinks -- return
/// `None`.
fn materialize_tar_entry<R: Read>(
    entry: &mut ::tar::Entry<'_, R>,
    out: &Path,
    pax_sparse: Option<&PaxSparseMember>,
    buf: &mut [u8],
) -> Result<Option<File>, io::Error> {
    let ty = entry.header().entry_type();
    if ty.is_dir() {
        fs::create_dir_all(out)?;
        return Ok(None);
    }
    // No `create_dir_all` here: `prepare_output_path` created every
    // intermediate directory for this member when the path was prepared, so
    // this only ever issued a `mkdir` that returned EEXIST -- once per file.
    if ty.is_symlink() {
        let Some(bytes) = entry.link_name_bytes() else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "symlink is missing a target",
            ));
        };
        let target = path_from_bytes(&bytes);
        crate::links::create_link(&target, out)?;
        return Ok(None);
    }
    let mut file = File::create(out)?;
    if let Some(sparse) = pax_sparse {
        // A10: libarchive/GNU PAX sparse member — replay its in-band map and
        // packed data, rejecting impossible maps before trust.
        if let Some(map) = &sparse.map_record {
            crate::sparse::copy_pax_sparse_map(entry, &mut file, sparse.realsize, map)?;
        } else {
            crate::sparse::copy_pax_sparse(entry, &mut file, sparse.realsize)?;
        }
        return Ok(Some(file));
    }
    if ty.is_gnu_sparse() {
        // A10: GNU old-format sparse member. Replay the logical stream but
        // leave all-zero runs unwritten so holes are recreated.
        crate::sparse::copy_sparse(entry, &mut file, entry.size())?;
        return Ok(Some(file));
    }
    copy_member(entry, &mut file, buf)?;
    Ok(Some(file))
}

/// The per-member safety rules (A3), applied incrementally.
///
/// These used to run as a whole-archive pre-scan over a spooled copy of the
/// decoded tar, which capped every read operation at the spool limit. Every
/// rule here is incremental, so folding it into the single decode pass gives
/// the same verdict without the spool: a violating member is rejected when it
/// is reached, before anything it would have written is committed.
pub(crate) struct MemberValidator {
    plan: sanitize::MemberPlan,
}

impl MemberValidator {
    pub(crate) fn new() -> Self {
        Self {
            plan: sanitize::MemberPlan::new(),
        }
    }

    /// Validate one member by its normalized, pre-strip name. Called for every
    /// member, including ones selection will skip, so duplicate and collision
    /// detection see the whole archive exactly as the pre-scan did.
    pub(crate) fn accept<R: Read>(
        &mut self,
        entry: &::tar::Entry<'_, R>,
        root: &Path,
        rel: &Path,
    ) -> Result<(), Error> {
        self.plan.add(rel)?;
        check_link_target(entry, root, rel)?;
        Ok(())
    }

    /// Members seen so far. Complete only once the stream is exhausted, which
    /// is why `--member` requests are confirmed at end of stream.
    pub(crate) fn members(&self) -> &HashSet<PathBuf> {
        self.plan.members()
    }

    pub(crate) fn into_members(self) -> HashSet<PathBuf> {
        self.plan.into_members()
    }
}

/// Validate an entire archive before an in-place restore writes anything.
///
/// `--here` has no staging tree to discard, so A3 needs the whole member list
/// checked up front. The archive is re-decoded from its path rather than
/// spooled, so this costs a second decode but no temporary space and imposes
/// no size ceiling.
///
/// Reading from stdin is the one case that cannot be re-decoded. Rather than
/// silently reintroducing a bounded spool, that combination is refused with a
/// pointer at the staged restore, which has no such limit.
fn prevalidate_before_in_place(job: &Job, root: &Path) -> Result<Option<usize>, Error> {
    let Kind::Extract { archive, .. } = &job.kind else {
        return Ok(None);
    };
    if archive == Path::new("-") {
        return Err(Error::usage(
            "restoring in place from stdin cannot validate the archive before writing; \
             restore into a directory instead (drop --here), or save the archive to a file first",
        ));
    }
    let hint = Some(Format {
        container: job.container,
        codec: job.codec,
    });
    let (_, opened) = open::open(archive, hint)?;
    match opened {
        Opened::Tar(reader, _volume) => {
            let members = validate_tar(reader, root)?;
            job.selection.validate_exact_requests(&members)?;
            Ok(Some(members.len()))
        }
        // Non-tar containers do not reach `extract_tar`.
        _ => Ok(None),
    }
}

/// Metadata-only validation pass over a decoded tar.
///
/// Only `--here` (in-place) restores need this: they write straight into the
/// destination, so a late violation cannot be undone by discarding a staging
/// tree. Every other path validates inline during its single pass.
pub(crate) fn validate_tar<R: Read>(reader: R, root: &Path) -> Result<HashSet<PathBuf>, Error> {
    let mut validator = MemberValidator::new();
    let mut archive = ::tar::Archive::new(reader);
    for entry in archive
        .entries()
        .map_err(|e| Error::corrupt(e.to_string()))?
    {
        let mut entry = entry.map_err(|e| Error::corrupt(e.to_string()))?;
        if is_tar_metadata(entry.header().entry_type()) {
            continue;
        }
        let raw_path = path_from_bytes(&entry.path_bytes());
        // Resolve PAX sparse wrappers to their real member so the validated
        // member plan matches what extraction materializes.
        let member_rel = match pax_sparse_member(&mut entry)? {
            Some(sparse) => sparse.name,
            None => raw_path,
        };
        let rel = match sanitize::normalize_member_or_root(&member_rel)? {
            // U8: the `./` root carries no member to validate.
            sanitize::RootOrMember::Root if entry.header().entry_type().is_dir() => continue,
            sanitize::RootOrMember::Root => {
                return Err(Error::unsafe_path(&member_rel, "empty path"));
            }
            sanitize::RootOrMember::Member(rel) => rel,
        };
        validator.accept(&entry, root, &rel)?;
    }
    Ok(validator.into_members())
}

/// Verify an archive in one streaming pass.
///
/// Like listing, this materializes nothing, so members are validated as they
/// are decoded rather than from a spooled copy. Temporary-space use is O(1) in
/// archive size.
fn test_tar<R: Read>(reader: R, job: &Job, summary: &mut ReadSummary) -> Result<Outcome, Error> {
    let reader = io::BufReader::with_capacity(job.buf_size, reader);
    let root = std::env::current_dir().map_err(Error::Io)?;
    let mut validator = MemberValidator::new();
    let mut archive = ::tar::Archive::new(reader);
    let mut manifest_bytes = None;
    let mut signature_bytes = None;
    let mut observed = Vec::new();
    let mut hard_links = Vec::new();
    for entry in archive
        .entries()
        .map_err(|e| Error::corrupt(e.to_string()))?
    {
        let mut entry = entry.map_err(|e| Error::corrupt(e.to_string()))?;
        if is_tar_metadata(entry.header().entry_type()) {
            continue;
        }
        let raw_path = path_from_bytes(&entry.path_bytes());
        let pax_sparse = pax_sparse_member(&mut entry)?;
        let path = match &pax_sparse {
            Some(sparse) => sparse.name.clone(),
            None => raw_path,
        };
        let path = match sanitize::normalize_member_or_root(&path)? {
            // U8: the archive's own root is not a line in the listing.
            sanitize::RootOrMember::Root if entry.header().entry_type().is_dir() => continue,
            sanitize::RootOrMember::Root => {
                return Err(Error::unsafe_path(&path, "empty path"));
            }
            sanitize::RootOrMember::Member(path) => path,
        };
        validator.accept(&entry, &root, &path)?;
        // xc's own manifest and signature members are bookkeeping, not user
        // content: the receipt counts what the caller put in.
        if path != Path::new(crate::manifest::MEMBER_NAME)
            && path != Path::new(crate::manifest::SIGNATURE_MEMBER_NAME)
        {
            summary.entries += 1;
            summary.logical_bytes += pax_sparse.as_ref().map_or(entry.size(), |s| s.realsize);
        }
        if path == Path::new(crate::manifest::MEMBER_NAME) {
            manifest_bytes = Some(crate::manifest::read_member(&mut entry)?);
        } else if path == Path::new(crate::manifest::SIGNATURE_MEMBER_NAME) {
            signature_bytes = Some(crate::manifest::read_member(&mut entry)?);
        } else if entry.header().entry_type().is_hard_link() {
            let target = entry
                .link_name_bytes()
                .map(|bytes| sanitize::normalize_member(&path_from_bytes(&bytes)))
                .transpose()?;
            if let Some(target) = target {
                hard_links.push((
                    path.to_string_lossy().into_owned(),
                    target.to_string_lossy().into_owned(),
                    entry.header().mode().ok(),
                    entry
                        .header()
                        .mtime()
                        .ok()
                        .and_then(|value| i64::try_from(value).ok()),
                ));
            }
        } else if entry.header().entry_type().is_file()
            || entry.header().entry_type().is_gnu_sparse()
        {
            let mode = entry.header().mode().ok();
            let mtime = entry
                .header()
                .mtime()
                .ok()
                .and_then(|value| i64::try_from(value).ok());
            observed.push(crate::manifest::observed(
                &path.to_string_lossy(),
                match &pax_sparse {
                    Some(sparse) => sparse.realsize,
                    None => entry.size(),
                },
                mode,
                mtime,
                &mut entry,
            )?);
        } else {
            io::copy(&mut entry, &mut io::sink()).map_err(|e| Error::corrupt(e.to_string()))?;
        }
    }
    job.selection.validate_exact_requests(validator.members())?;
    if let Some(manifest) = manifest_bytes {
        let mut by_path: HashMap<_, _> = observed
            .iter()
            .map(|actual| (actual.path.clone(), actual.clone()))
            .collect();
        let pending = hard_links.clone();
        for (path, target, mode, mtime) in pending {
            let mut current = target;
            let mut visited = HashSet::new();
            while !by_path.contains_key(&current) {
                let Some((_, next, _, _)) = hard_links.iter().find(|(name, ..)| name == &current)
                else {
                    break;
                };
                if !visited.insert(current.clone()) {
                    break;
                }
                current = next.clone();
            }
            if let Some(base) = by_path.get(&current) {
                let actual = crate::manifest::Observed {
                    path: path.clone(),
                    size: base.size,
                    sha256: base.sha256.clone(),
                    mode,
                    mtime,
                };
                by_path.insert(path, actual.clone());
                observed.push(actual);
            }
        }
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

fn check_link_target<R: Read>(
    entry: &::tar::Entry<'_, R>,
    dest_canon: &Path,
    rel: &Path,
) -> Result<(), Error> {
    let ty = entry.header().entry_type();
    if !ty.is_symlink() && !ty.is_hard_link() {
        return Ok(());
    }
    let Some(bytes) = entry.link_name_bytes() else {
        return Ok(());
    };
    let target = path_from_bytes(&bytes);
    if ty.is_hard_link() {
        let sanitized = sanitize::normalize_member(&target)?;
        sanitize::ensure_inside(dest_canon, &dest_canon.join(sanitized))?;
        return Ok(());
    }
    let parent = dest_canon.join(rel.parent().unwrap_or(Path::new("")));
    let target = sanitize::normalize_link_target(&target)?;
    sanitize::resolve_link_inside(dest_canon, &parent, &target)?;
    Ok(())
}

pub(crate) fn prepare_output_path(dest_canon: &Path, rel: &Path) -> Result<PathBuf, Error> {
    let mut cur = dest_canon.to_path_buf();
    // Whether any component of this member resolved through a symlink. When
    // none did, `cur` is `dest_canon` plus normal components that were each
    // verified (or created) as directories on the way down, so it is inside the
    // destination by construction and the closing `canonicalize` below has
    // nothing left to discover.
    let mut followed_symlink = false;
    let comps: Vec<_> = rel.components().collect();
    for (i, comp) in comps.iter().enumerate() {
        let std::path::Component::Normal(part) = comp else {
            return Err(Error::unsafe_path(rel, "invalid path component"));
        };
        cur.push(part);
        let last = i + 1 == comps.len();
        match fs::symlink_metadata(&cur) {
            Ok(meta) if meta.is_symlink() => {
                if last {
                    // Do not follow or remove a final symlink here. The
                    // conflict policy decides whether it is kept, replaced,
                    // or reported before any destructive write happens.
                } else {
                    let real = fs::canonicalize(&cur).map_err(|e| Error::io_path(&cur, e))?;
                    sanitize::ensure_inside(dest_canon, &real)?;
                    cur = real;
                    followed_symlink = true;
                }
            }
            Ok(meta) if !last && !meta.is_dir() => {
                return Err(Error::io_path(
                    &cur,
                    io::Error::new(io::ErrorKind::AlreadyExists, "not a directory"),
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if !last {
                    fs::create_dir(&cur).map_err(|e| Error::io_path(&cur, e))?;
                }
            }
            Err(e) => return Err(Error::io_path(&cur, e)),
        }
    }
    // `canonicalize` resolves every component of the absolute path, so its cost
    // scales with how deep the destination sits on disk, not with the archive:
    // one `readlink` per component, per member. Only a member that actually
    // traversed a symlink can have moved outside the destination, so only that
    // case needs re-checking.
    if followed_symlink && let Some(parent) = cur.parent() {
        let parent = fs::canonicalize(parent).map_err(|e| Error::io_path(parent, e))?;
        sanitize::ensure_inside(dest_canon, &parent)?;
    }
    Ok(cur)
}

/// A destination for tree extraction. By default it writes into a sibling
/// staging directory and leaves the real destination untouched until decoding
/// completes. `--in-place` retains the old direct-write behavior for callers
/// that cannot afford the staging space.
pub(crate) struct TreeTarget {
    final_root: PathBuf,
    write_root: PathBuf,
    transaction: Option<TreeTransaction>,
    /// The staging tree's parent chain, resolved incrementally. Only used for
    /// a staged restore; see `StageStack`.
    stage_parents: StageStack,
}

/// The staging tree's current parent chain, resolved once and then extended.
///
/// This is `DirStack`'s problem one phase earlier. The previous version
/// remembered a single parent path and, whenever it changed, re-walked the
/// whole chain from the staging root with a `symlink_metadata` per component.
/// At 4.1 files per directory that walk ran for roughly every fourth member
/// and repeated three components it had already verified.
///
/// Keeping the resolved chain means a directory change costs only the
/// components that differ. It holds paths rather than descriptors because the
/// caller still needs a path to create the member at.
///
/// The trust model is the previous memo's, made finer-grained: a shared prefix
/// was verified — or created — by this same walk, and the staging tree only
/// ever grows while extraction runs, so nothing can move out from under it.
#[derive(Default)]
struct StageStack {
    names: Vec<OsString>,
    /// `paths[i]` is the resolved directory after `names[..=i]`. It is not
    /// simply the root joined with those names: following a symlink re-roots
    /// the walk at the canonical target.
    paths: Vec<PathBuf>,
}

impl StageStack {
    /// The directory a member with this relative parent should be written
    /// into, creating what is missing.
    fn resolve<'a>(&'a mut self, root: &'a Path, parent_rel: &Path) -> Result<&'a Path, Error> {
        let mut wanted: Vec<&OsStr> = Vec::new();
        for component in parent_rel.components() {
            let std::path::Component::Normal(name) = component else {
                return Err(Error::unsafe_path(parent_rel, "invalid path component"));
            };
            wanted.push(name);
        }
        let mut shared = 0;
        while shared < self.names.len()
            && shared < wanted.len()
            && self.names[shared].as_os_str() == wanted[shared]
        {
            shared += 1;
        }
        self.names.truncate(shared);
        self.paths.truncate(shared);
        for name in &wanted[shared..] {
            let base = self.paths.last().map_or(root, |path| path.as_path());
            let mut cur = base.join(name);
            match fs::symlink_metadata(&cur) {
                Ok(meta) if meta.is_symlink() => {
                    // A member can name a symlink as its own parent. Resolve
                    // it and re-check containment before descending; every
                    // component after this one is joined onto the verified
                    // target, so the destination stays closed under the walk.
                    let real = fs::canonicalize(&cur).map_err(|e| Error::io_path(&cur, e))?;
                    sanitize::ensure_inside(root, &real)?;
                    cur = real;
                }
                Ok(meta) if !meta.is_dir() => {
                    return Err(Error::io_path(
                        &cur,
                        io::Error::new(io::ErrorKind::AlreadyExists, "not a directory"),
                    ));
                }
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    fs::create_dir(&cur).map_err(|e| Error::io_path(&cur, e))?;
                }
                Err(e) => return Err(Error::io_path(&cur, e)),
            }
            self.paths.push(cur);
            self.names.push(name.to_os_string());
        }
        Ok(self.paths.last().map_or(root, |path| path.as_path()))
    }
}

struct TreeTransaction {
    stage: TempDir,
    _guard: TempGuard,
    final_root: PathBuf,
    entries: Vec<StagedEntry>,
}

struct StagedEntry {
    rel: PathBuf,
    incoming: IncomingKind,
    action: ConflictAction,
}

pub(crate) enum PreparedMember {
    Write(PathBuf),
    Skip { reason: String },
}

impl TreeTarget {
    pub(crate) fn new(dest_dir: &Path, in_place: bool) -> Result<Self, Error> {
        if dest_dir.exists() && !dest_dir.is_dir() {
            return Err(Error::usage(format!(
                "destination '{}' is not a directory",
                dest_dir.display()
            )));
        }
        let final_root = canonical_future_path(dest_dir)?;
        if in_place {
            fs::create_dir_all(&final_root).map_err(|e| Error::io_path(&final_root, e))?;
            let write_root = final_root
                .canonicalize()
                .map_err(|e| Error::io_path(&final_root, e))?;
            return Ok(Self {
                final_root: write_root.clone(),
                write_root,
                transaction: None,
                stage_parents: StageStack::default(),
            });
        }

        let stage_parent = nearest_existing_dir(&final_root)?;
        let stage = tempfile::Builder::new()
            .prefix(".xc-stage-")
            .tempdir_in(&stage_parent)
            .map_err(|e| Error::io_path(&stage_parent, e))?;
        let guard = TempGuard::new(stage.path().to_path_buf());
        let write_root = stage.path().to_path_buf();
        Ok(Self {
            final_root: final_root.clone(),
            write_root,
            transaction: Some(TreeTransaction {
                stage,
                _guard: guard,
                final_root,
                entries: Vec::new(),
            }),
            stage_parents: StageStack::default(),
        })
    }

    pub(crate) fn final_root(&self) -> &Path {
        &self.final_root
    }

    pub(crate) fn write_root(&self) -> &Path {
        &self.write_root
    }

    pub(crate) fn prepare_member(
        &mut self,
        rel: &Path,
        incoming: IncomingKind,
        incoming_mtime: Option<SystemTime>,
        policy: ConflictPolicy,
    ) -> Result<PreparedMember, Error> {
        let final_path = self.final_root.join(rel);
        let action = if self.transaction.is_some() {
            decide_conflict_policy(&final_path, incoming, incoming_mtime, policy)?
        } else {
            apply_conflict_policy(&final_path, incoming, incoming_mtime, policy)?
        };
        let ConflictAction::Skip { reason } = action else {
            // A staged restore writes into a tree this process created and
            // only ever adds to, so the parent chain can be carried forward
            // between members. `--here` writes into the real destination,
            // where the walk is a live safety check against paths that changed
            // underneath us, so there it runs in full for every member.
            let out = if self.transaction.is_some() {
                let leaf = rel
                    .file_name()
                    .ok_or_else(|| Error::unsafe_path(rel, "member has no final path component"))?;
                let parent_rel = rel.parent().unwrap_or(Path::new(""));
                self.stage_parents
                    .resolve(&self.write_root, parent_rel)?
                    .join(leaf)
            } else {
                prepare_output_path(&self.write_root, rel)?
            };
            if let Some(txn) = &mut self.transaction {
                txn.entries.push(StagedEntry {
                    rel: rel.to_path_buf(),
                    incoming,
                    action,
                });
            }
            return Ok(PreparedMember::Write(out));
        };
        Ok(PreparedMember::Skip { reason })
    }

    pub(crate) fn commit(mut self) -> Result<(), Error> {
        if let Some(txn) = &mut self.transaction {
            txn.commit()?;
        }
        Ok(())
    }
}

impl TreeTransaction {
    fn commit(&mut self) -> Result<(), Error> {
        let mut journal = CommitJournal::default();
        set_transaction_committing(true);
        let result = self.commit_inner(&mut journal);
        if result.is_err() || super::was_interrupted() {
            // The rollback stays inside the protected window. It is as much a
            // transaction as the commit was: a Ctrl-C that tore it in half
            // would leave exactly the half-restored tree both exist to
            // prevent, and would leave it while the handler reported a clean
            // one.
            self.rollback(&mut journal);
            set_transaction_committing(false);
            if super::was_interrupted() {
                return Err(Error::Interrupted);
            }
            return result;
        }
        set_transaction_committing(false);
        self._guard.commit();
        Ok(())
    }

    fn commit_inner(&mut self, journal: &mut CommitJournal) -> Result<(), Error> {
        // `final_root` may legitimately be a new destination. Establish it
        // once, then all member operations below reopen it with O_NOFOLLOW.
        if !self.final_root.exists() {
            fs::create_dir_all(&self.final_root)
                .map_err(|e| Error::io_path(&self.final_root, e))?;
            journal.created_dirs.push(self.final_root.clone());
        }
        // Move leaves first. Directories are created afterwards, which avoids
        // moving a staged directory out from underneath its staged children.
        //
        // Both trees are held open as descriptor stacks for the whole commit.
        // Installing a leaf then costs one `linkat` and one `unlinkat` against
        // an already-open parent on each side, and changing directory costs
        // only the components that actually differ from the last one.
        #[cfg(unix)]
        let mut dest = DirStack::new(&self.final_root, true)?;
        #[cfg(unix)]
        let mut stage = DirStack::new(self.stage.path(), false)?;
        for entry in self
            .entries
            .iter()
            .filter(|entry| entry.incoming != IncomingKind::Directory)
        {
            self.commit_leaf(
                entry,
                journal,
                #[cfg(unix)]
                &mut dest,
                #[cfg(unix)]
                &mut stage,
            )?;
            if super::was_interrupted() {
                return Err(Error::Interrupted);
            }
        }
        for entry in self
            .entries
            .iter()
            .filter(|entry| entry.incoming == IncomingKind::Directory)
        {
            self.commit_directory(
                entry,
                journal,
                #[cfg(unix)]
                &mut dest,
            )?;
            if super::was_interrupted() {
                return Err(Error::Interrupted);
            }
        }
        Ok(())
    }

    #[cfg(unix)]
    fn commit_leaf(
        &self,
        entry: &StagedEntry,
        journal: &mut CommitJournal,
        dest: &mut DirStack,
        stage: &mut DirStack,
    ) -> Result<(), Error> {
        let parent_rel = entry.rel.parent().unwrap_or(Path::new(""));
        let leaf = entry
            .rel
            .file_name()
            .ok_or_else(|| Error::unsafe_path(&entry.rel, "member has no final path component"))?;
        if entry.action == ConflictAction::Replace {
            let final_path = self.final_root.join(&entry.rel);
            backup_existing(
                &self.final_root,
                &final_path,
                &self.stage,
                &entry.rel,
                journal,
            )?;
            // A backup renames the destination out of the way, which can
            // invalidate a descriptor either stack is holding. Rare enough
            // that dropping both and re-walking is the honest thing to do.
            dest.reset();
            stage.reset();
        }
        // Raw descriptors, because the two stacks cannot be borrowed at once.
        // Both stay valid until the next `descend`, which is after the link.
        let dest_fd = dest.descend(parent_rel, journal)?.as_raw_fd();
        let stage_fd = stage.descend(parent_rel, journal)?.as_raw_fd();
        // There used to be an `exists()` probe here -- a `statx` per member --
        // to catch a destination that appeared while the restore was staged.
        // `linkat` without AT_SYMLINK_FOLLOW already refuses to replace, so
        // the probe was both redundant and racy: this reports the same
        // conflict, decided atomically by the kernel.
        link_staged_leaf(stage_fd, dest_fd, leaf).map_err(|e| {
            let final_path = self.final_root.join(&entry.rel);
            if e.kind() == io::ErrorKind::AlreadyExists {
                Error::conflict(
                    &final_path,
                    "destination changed while extraction was staged",
                )
            } else {
                Error::io_path(&final_path, e)
            }
        })?;
        journal.installed_leaves += 1;
        Ok(())
    }

    #[cfg(not(unix))]
    fn commit_leaf(&self, entry: &StagedEntry, journal: &mut CommitJournal) -> Result<(), Error> {
        let final_path = self.final_root.join(&entry.rel);
        ensure_directory_relative(
            &self.final_root,
            entry.rel.parent().unwrap_or(Path::new("")),
            journal,
        )?;
        if entry.action == ConflictAction::Replace {
            backup_existing(
                &self.final_root,
                &final_path,
                &self.stage,
                &entry.rel,
                journal,
            )?;
        } else if final_path.exists() {
            return Err(Error::conflict(
                &final_path,
                "destination changed while extraction was staged",
            ));
        }
        let staged = self.stage.path().join(&entry.rel);
        move_staged_leaf(&self.final_root, &staged, &entry.rel)
            .map_err(|e| Error::io_path(&final_path, e))?;
        journal.installed_leaves += 1;
        Ok(())
    }

    fn commit_directory(
        &self,
        entry: &StagedEntry,
        journal: &mut CommitJournal,
        #[cfg(unix)] dest: &mut DirStack,
    ) -> Result<(), Error> {
        if entry.action == ConflictAction::Replace {
            let final_path = self.final_root.join(&entry.rel);
            backup_existing(
                &self.final_root,
                &final_path,
                &self.stage,
                &entry.rel,
                journal,
            )?;
            #[cfg(unix)]
            dest.reset();
        }
        #[cfg(unix)]
        {
            dest.descend(&entry.rel, journal)?;
            Ok(())
        }
        #[cfg(not(unix))]
        ensure_directory_relative(&self.final_root, &entry.rel, journal)
    }

    /// Undo a commit that failed partway.
    ///
    /// Leaves are installed in `entries` order with directories filtered out,
    /// so a count names every file that was created. Retaining a `PathBuf` per
    /// member for a path taken only on failure cost an allocation each and
    /// tens of megabytes on a large restore.
    fn rollback(&self, journal: &mut CommitJournal) {
        let installed: Vec<&StagedEntry> = self
            .entries
            .iter()
            .filter(|entry| entry.incoming != IncomingKind::Directory)
            .take(journal.installed_leaves)
            .collect();
        for entry in installed.into_iter().rev() {
            let _ = fs::remove_file(self.final_root.join(&entry.rel));
        }
        journal.rollback();
    }
}

#[derive(Default)]
struct CommitJournal {
    /// How many leaves have been installed, in `entries` order. See
    /// `TreeTransaction::rollback`.
    installed_leaves: usize,
    created_dirs: Vec<PathBuf>,
    backups: Vec<(PathBuf, PathBuf)>,
}

impl CommitJournal {
    fn rollback(&mut self) {
        for (backup, original) in self.backups.iter().rev() {
            let _ = fs::rename(backup, original);
        }
        for path in self.created_dirs.iter().rev() {
            let _ = fs::remove_dir(path);
        }
    }
}

fn backup_existing(
    root: &Path,
    final_path: &Path,
    stage: &TempDir,
    rel: &Path,
    journal: &mut CommitJournal,
) -> Result<(), Error> {
    let backup = stage.path().join(".xc-backup").join(rel);
    if let Some(parent) = backup.parent() {
        fs::create_dir_all(parent).map_err(|e| Error::io_path(parent, e))?;
    }
    move_existing_to_backup(root, rel, &backup).map_err(|e| Error::io_path(final_path, e))?;
    journal.backups.push((backup, final_path.to_path_buf()));
    Ok(())
}

/// Create destination directories relative to a no-follow root handle. The
/// fallback is intentionally conservative: it rechecks each existing parent
/// and rejects a symlink rather than traversing it.
/// The Unix commit path walks the chain with `DirStack` instead, which reuses
/// the descriptors it already holds.
#[cfg(not(unix))]
fn ensure_directory_relative(
    root: &Path,
    rel: &Path,
    journal: &mut CommitJournal,
) -> Result<(), Error> {
    let path = root.join(rel);
    ensure_directory(&path, journal)
}

#[cfg(unix)]
fn open_directory_no_follow(path: &Path) -> Result<File, Error> {
    let c = c_path(path).map_err(Error::Io)?;
    // SAFETY: c is NUL-terminated and remains alive for this syscall.
    let fd = unsafe {
        libc::open(
            c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
        )
    };
    if fd < 0 {
        return Err(Error::io_path(path, io::Error::last_os_error()));
    }
    // SAFETY: open returned a new owned file descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}

#[cfg(unix)]
fn open_child_directory_no_follow(parent: &File, name: &OsStr) -> io::Result<File> {
    let c = c_name(name)?;
    // SAFETY: parent fd and component are valid for openat.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            c.as_ptr(),
            libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: openat returned a new owned descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}

#[cfg(unix)]
fn mkdir_at(parent: &File, name: &OsStr) -> io::Result<()> {
    let c = c_name(name)?;
    // SAFETY: parent fd and component are valid for mkdirat.
    let rc = unsafe { libc::mkdirat(parent.as_raw_fd(), c.as_ptr(), 0o755) };
    if rc != 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(unix)]
fn c_name(name: &OsStr) -> io::Result<std::ffi::CString> {
    std::ffi::CString::new(name.as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"))
}

#[cfg(unix)]
fn c_path(path: &Path) -> io::Result<std::ffi::CString> {
    c_name(path.as_os_str())
}

/// The destination (or staging) directory chain, held open as a stack of
/// descriptors.
///
/// Members arrive grouped by directory, and consecutive directories normally
/// differ only in their last component. The previous cache remembered one
/// parent and re-walked from the root whenever it changed: an `open` on the
/// root plus a `mkdirat` and an `openat` per component. In a tree averaging
/// four files per directory that walk ran once every four members -- 95k
/// full-depth walks on the 391,845-member corpus, which the profile showed
/// as roughly a sixth of the entire restore.
///
/// Keeping the chain open turns a directory change into work proportional to
/// the components that actually differ, which is usually one.
///
/// It needs no invalidation from the leaf loop: `commit_inner` installs every
/// leaf before it commits any directory, so no directory can move out from
/// under a held descriptor. The one thing that can is a backup renaming a
/// destination aside, and both call sites `reset` when that happens.
#[cfg(unix)]
struct DirStack {
    root_path: PathBuf,
    root: File,
    /// Components of the currently open chain, parallel to `dirs`.
    names: Vec<OsString>,
    dirs: Vec<File>,
    /// Whether a missing component should be created. True for the
    /// destination, false for the staging tree, where every directory was
    /// already made when the member was staged.
    create: bool,
}

#[cfg(unix)]
impl DirStack {
    fn new(root: &Path, create: bool) -> Result<Self, Error> {
        Ok(Self {
            root_path: root.to_path_buf(),
            root: open_directory_no_follow(root)?,
            names: Vec::new(),
            dirs: Vec::new(),
            create,
        })
    }

    /// Drop the whole cached chain. Used when something outside this stack
    /// may have renamed a directory it is holding open.
    fn reset(&mut self) {
        self.names.clear();
        self.dirs.clear();
    }

    /// A descriptor for `rel` beneath the root, reusing however much of the
    /// open chain `rel` still shares.
    fn descend(&mut self, rel: &Path, journal: &mut CommitJournal) -> Result<&File, Error> {
        let mut wanted: Vec<&OsStr> = Vec::new();
        for component in rel.components() {
            let std::path::Component::Normal(name) = component else {
                return Err(Error::unsafe_path(rel, "invalid destination component"));
            };
            wanted.push(name);
        }
        let mut shared = 0;
        while shared < self.names.len()
            && shared < wanted.len()
            && self.names[shared].as_os_str() == wanted[shared]
        {
            shared += 1;
        }
        self.names.truncate(shared);
        self.dirs.truncate(shared);
        for name in &wanted[shared..] {
            let parent = self.dirs.last().unwrap_or(&self.root);
            if self.create {
                match mkdir_at(parent, name) {
                    Ok(()) => journal.created_dirs.push(self.assemble(name)),
                    Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(err) => return Err(Error::io_path(self.assemble(name), err)),
                }
            }
            let child =
                open_child_directory_no_follow(self.dirs.last().unwrap_or(&self.root), name)
                    .map_err(|e| Error::io_path(self.assemble(name), e))?;
            self.dirs.push(child);
            self.names.push(name.to_os_string());
        }
        Ok(self.dirs.last().unwrap_or(&self.root))
    }

    /// The full path of a child of the currently open chain. Only used to
    /// name a directory in the journal or in an error, both rare.
    fn assemble(&self, name: &OsStr) -> PathBuf {
        let mut path = self.root_path.clone();
        path.extend(&self.names);
        path.push(name);
        path
    }
}

/// Install one staged leaf into the destination, both parents already open.
///
/// `linkat` without `AT_SYMLINK_FOLLOW` is an atomic no-replace install: an
/// attacker who creates the destination first wins with `EEXIST` rather than
/// being silently overwritten. Addressing both sides by descriptor also keeps
/// the kernel from resolving a full path twice per member.
#[cfg(unix)]
fn link_staged_leaf(stage_fd: RawFd, dest_fd: RawFd, leaf: &OsStr) -> io::Result<()> {
    let name = c_name(leaf)?;
    // SAFETY: both descriptors are open directories owned by the caller's
    // stacks, and `name` is NUL-terminated and alive across both calls.
    let rc = unsafe { libc::linkat(stage_fd, name.as_ptr(), dest_fd, name.as_ptr(), 0) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: as above.
    let rc = unsafe { libc::unlinkat(stage_fd, name.as_ptr(), 0) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Install one staged leaf at its final name, off unix.
///
/// Three attempts, weakest assumption last:
///
/// 1. `rename`. Same volume by construction — the staging directory is a
///    sibling of the destination — so this is the case that runs, and it moves
///    the name in one operation.
/// 2. `hard_link` then `remove_file`. This is what the unix path does with
///    `linkat`/`unlinkat`. It is the fallback rather than the first choice
///    because a staged symlink would be linked to its *target*, and because
///    FAT/exFAT and most network shares have no hard links at all.
/// 3. `copy` then `remove_file`, for a staging directory that ended up on a
///    different volume than the destination.
///
/// Unlike `linkat`, `rename` on Windows replaces an existing name without
/// complaint, so the caller's `exists()` probe — not the filesystem — is what
/// stops a destination that appeared while the restore was staged from being
/// overwritten. That probe is a check-then-act, which is the gap the module
/// comment on Windows staging records.
#[cfg(not(unix))]
fn move_staged_leaf(root: &Path, staged: &Path, rel: &Path) -> io::Result<()> {
    let dest = root.join(rel);
    let rename_err = match fs::rename(staged, &dest) {
        Ok(()) => return Ok(()),
        Err(err) => err,
    };
    if fs::hard_link(staged, &dest).is_ok() {
        return fs::remove_file(staged);
    }
    if fs::copy(staged, &dest).is_ok() {
        return fs::remove_file(staged);
    }
    // Report the first failure: it is the one that describes the real
    // obstacle, and the other two only ever ran because it happened.
    Err(rename_err)
}

fn move_existing_to_backup(root: &Path, rel: &Path, backup: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        let parent_rel = rel.parent().unwrap_or(Path::new(""));
        let leaf = rel
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "missing member name"))?;
        let mut parent = open_directory_no_follow(root).map_err(|e| match e {
            Error::IoPath { source, .. } => source,
            other => io::Error::other(other.to_string()),
        })?;
        for component in parent_rel.components() {
            let std::path::Component::Normal(name) = component else {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid member path",
                ));
            };
            parent = open_child_directory_no_follow(&parent, name)?;
        }
        let from = c_name(leaf)?;
        let to = c_path(backup)?;
        let rc = unsafe {
            libc::renameat(
                parent.as_raw_fd(),
                from.as_ptr(),
                libc::AT_FDCWD,
                to.as_ptr(),
            )
        };
        if rc != 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
    #[cfg(not(unix))]
    {
        fs::rename(root.join(rel), backup)
    }
}

#[cfg(not(unix))]
fn ensure_directory(path: &Path, journal: &mut CommitJournal) -> Result<(), Error> {
    let mut missing = Vec::new();
    let mut cursor = path;
    loop {
        match fs::symlink_metadata(cursor) {
            Ok(meta) if meta.is_dir() => break,
            Ok(_) => {
                return Err(Error::io_path(
                    cursor,
                    io::Error::new(io::ErrorKind::AlreadyExists, "not a directory"),
                ));
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                missing.push(cursor.to_path_buf());
                cursor = cursor.parent().ok_or_else(|| {
                    Error::io_path(
                        path,
                        io::Error::new(io::ErrorKind::NotFound, "no existing parent"),
                    )
                })?;
            }
            Err(err) => return Err(Error::io_path(cursor, err)),
        }
    }
    for dir in missing.into_iter().rev() {
        fs::create_dir(&dir).map_err(|e| Error::io_path(&dir, e))?;
        journal.created_dirs.push(dir);
    }
    Ok(())
}

fn canonical_future_path(path: &Path) -> Result<PathBuf, Error> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map_err(Error::Io)?.join(path)
    };
    let mut cursor = absolute.as_path();
    let mut missing = Vec::new();
    while !cursor.exists() {
        let name = cursor.file_name().ok_or_else(|| {
            Error::io_path(
                path,
                io::Error::new(io::ErrorKind::NotFound, "no existing parent"),
            )
        })?;
        missing.push(name.to_os_string());
        cursor = cursor.parent().ok_or_else(|| {
            Error::io_path(
                path,
                io::Error::new(io::ErrorKind::NotFound, "no existing parent"),
            )
        })?;
    }
    let mut canonical = cursor
        .canonicalize()
        .map_err(|e| Error::io_path(cursor, e))?;
    for part in missing.iter().rev() {
        canonical.push(part);
    }
    Ok(canonical)
}

fn nearest_existing_dir(path: &Path) -> Result<PathBuf, Error> {
    let mut cursor = path.parent().ok_or_else(|| {
        Error::io_path(
            path,
            io::Error::new(io::ErrorKind::NotFound, "no parent directory"),
        )
    })?;
    loop {
        match fs::metadata(cursor) {
            Ok(meta) if meta.is_dir() => {
                return cursor.canonicalize().map_err(|e| Error::io_path(cursor, e));
            }
            Ok(_) => {
                return Err(Error::io_path(
                    cursor,
                    io::Error::new(io::ErrorKind::AlreadyExists, "not a directory"),
                ));
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                cursor = cursor.parent().ok_or_else(|| Error::io_path(path, err))?;
            }
            Err(err) => return Err(Error::io_path(cursor, err)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum IncomingKind {
    File,
    Directory,
    Link,
    Other,
}

impl IncomingKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::File => "file",
            Self::Directory => "directory",
            Self::Link => "link",
            Self::Other => "special entry",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ConflictAction {
    Write,
    Replace,
    Skip { reason: String },
}

fn incoming_kind(entry_type: ::tar::EntryType) -> IncomingKind {
    if entry_type.is_dir() {
        IncomingKind::Directory
    } else if entry_type.is_symlink() || entry_type.is_hard_link() {
        IncomingKind::Link
    } else if entry_type.is_file() || entry_type.is_gnu_sparse() {
        IncomingKind::File
    } else {
        IncomingKind::Other
    }
}

pub(crate) fn tar_mtime<R: Read>(entry: &::tar::Entry<'_, R>) -> Option<SystemTime> {
    entry.header().mtime().ok().and_then(|seconds| {
        SystemTime::UNIX_EPOCH.checked_add(std::time::Duration::from_secs(seconds))
    })
}

/// Decide whether an existing destination may be changed. This function never
/// mutates the destination, so transactional extraction can make the decision
/// before data is staged.
pub(crate) fn decide_conflict_policy(
    out: &Path,
    incoming: IncomingKind,
    incoming_mtime: Option<SystemTime>,
    policy: ConflictPolicy,
) -> Result<ConflictAction, Error> {
    let existing = match fs::symlink_metadata(out) {
        Ok(meta) => meta,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(ConflictAction::Write),
        Err(err) => return Err(Error::io_path(out, err)),
    };
    let existing_is_dir = existing.file_type().is_dir();

    // Existing directories are containers, not conflicting leaf paths. This
    // permits a normal archive restore to add children below an existing root.
    if incoming == IncomingKind::Directory && existing_is_dir {
        return Ok(ConflictAction::Write);
    }

    let existing_kind = if existing_is_dir {
        "directory"
    } else if existing.file_type().is_symlink() {
        "link"
    } else {
        "file"
    };
    let reason = format!(
        "existing {existing_kind} kept; archive contains {} (use --overwrite to replace eligible paths)",
        incoming.as_str()
    );

    match policy {
        ConflictPolicy::KeepExisting => Ok(ConflictAction::Skip { reason }),
        ConflictPolicy::FailOnConflict => Err(Error::conflict(out, reason)),
        ConflictPolicy::OverwriteIfNewer => {
            let Some(incoming_mtime) = incoming_mtime else {
                return Ok(ConflictAction::Skip {
                    reason: format!(
                        "existing {existing_kind} kept; archive member has no usable modification time"
                    ),
                });
            };
            match existing.modified() {
                Ok(existing_mtime) if incoming_mtime <= existing_mtime => {
                    return Ok(ConflictAction::Skip {
                        reason: format!(
                            "existing {existing_kind} kept; it is as new or newer than the archive member"
                        ),
                    });
                }
                Ok(_) => {}
                Err(_) => {
                    return Ok(ConflictAction::Skip {
                        reason: format!(
                            "existing {existing_kind} kept; its modification time is unavailable"
                        ),
                    });
                }
            }
            replacement_action(out, existing_is_dir, incoming)
        }
        ConflictPolicy::Overwrite => replacement_action(out, existing_is_dir, incoming),
    }
}

/// Apply a previously evaluated conflict policy for in-place extraction.
pub(crate) fn apply_conflict_policy(
    out: &Path,
    incoming: IncomingKind,
    incoming_mtime: Option<SystemTime>,
    policy: ConflictPolicy,
) -> Result<ConflictAction, Error> {
    let action = decide_conflict_policy(out, incoming, incoming_mtime, policy)?;
    if action == ConflictAction::Replace {
        remove_existing(out)?;
    }
    Ok(action)
}

fn replacement_action(
    out: &Path,
    existing_is_dir: bool,
    incoming: IncomingKind,
) -> Result<ConflictAction, Error> {
    if existing_is_dir {
        let mut children = fs::read_dir(out).map_err(|e| Error::io_path(out, e))?;
        if children.next().is_some() {
            return Ok(ConflictAction::Skip {
                reason: format!(
                    "existing non-empty directory kept; refusing to replace it with {}",
                    incoming.as_str()
                ),
            });
        }
    }
    Ok(ConflictAction::Replace)
}

fn remove_existing(out: &Path) -> Result<(), Error> {
    let meta = fs::symlink_metadata(out).map_err(|e| Error::io_path(out, e))?;
    if meta.file_type().is_dir() {
        fs::remove_dir(out).map_err(|e| Error::io_path(out, e))
    } else {
        fs::remove_file(out).map_err(|e| Error::io_path(out, e))
    }
}

/// List members in one streaming pass.
///
/// Listing materializes nothing, so there is nothing to validate *before*;
/// members are checked as they are read and `--member` requests are confirmed
/// once the stream ends. Temporary-space use is O(1) in archive size.
fn list_tar<R: Read>(reader: R, job: &Job) -> Result<Outcome, Error> {
    let reader = io::BufReader::with_capacity(job.buf_size, reader);
    let root = std::env::current_dir().map_err(Error::Io)?;
    let mut validator = MemberValidator::new();
    let mut archive = ::tar::Archive::new(reader);
    for entry in archive
        .entries()
        .map_err(|e| Error::corrupt(e.to_string()))?
    {
        let mut entry = entry.map_err(|e| Error::corrupt(e.to_string()))?;
        if is_tar_metadata(entry.header().entry_type()) {
            continue;
        }
        let raw_path = path_from_bytes(&entry.path_bytes());
        // A10: resolve libarchive PAX sparse wrappers to the real member and
        // report the logical size against the stored (packed) size.
        let pax_sparse = pax_sparse_member(&mut entry)?;
        let path = match &pax_sparse {
            Some(sparse) => sparse.name.clone(),
            None => raw_path,
        };
        let path = match sanitize::normalize_member_or_root(&path)? {
            // U8: the archive's own root is not a line in the listing.
            sanitize::RootOrMember::Root if entry.header().entry_type().is_dir() => continue,
            sanitize::RootOrMember::Root => {
                return Err(Error::unsafe_path(&path, "empty path"));
            }
            sanitize::RootOrMember::Member(path) => path,
        };
        validator.accept(&entry, &root, &path)?;
        if job.selection.decision(&path) != Decision::Include {
            io::copy(&mut entry, &mut io::sink())
                .map_err(|e| Error::corrupt(format!("{}: {e}", path.display())))?;
        } else if job.verbosity() >= 2 {
            // A10: verbose listing shows both the logical file size and the
            // number of bytes actually stored (allocated) for the member. For
            // dense members these are identical; sparse members differ and are
            // marked so the savings are visible.
            let logical = match &pax_sparse {
                Some(sparse) => sparse.realsize,
                None => entry.size(),
            };
            let allocated = entry.header().entry_size().unwrap_or(logical);
            let sparse = pax_sparse.is_some() || entry.header().entry_type().is_gnu_sparse();
            if sparse {
                writeln!(
                    io::stdout(),
                    "{logical}\t{allocated}\t{}\t(sparse)",
                    path.display()
                )?;
            } else {
                writeln!(io::stdout(), "{logical}\t{allocated}\t{}", path.display())?;
            }
        } else {
            writeln!(io::stdout(), "{}", path.display())?;
        }
    }
    job.selection.validate_exact_requests(validator.members())?;
    Ok(Outcome::Success)
}

fn extract_raw<R: Read>(
    mut reader: R,
    archive: &Path,
    dest_dir: &Path,
    format: Format,
    job: &Job,
) -> Result<Outcome, Error> {
    let stdin_file_destination =
        archive == Path::new("-") && dest_dir != Path::new(".") && !dest_dir.exists();
    let (root, name) = if job.raw_output_file
        || (dest_dir.exists() && !dest_dir.is_dir())
        || stdin_file_destination
    {
        // `xc -x file.zst outfile` — dest is a file path, not a directory.
        let parent = dest_dir.parent().unwrap_or_else(|| Path::new("."));
        let name = dest_dir.file_name().ok_or_else(|| {
            Error::usage(format!(
                "destination '{}' has no file name",
                dest_dir.display()
            ))
        })?;
        (parent, PathBuf::from(name))
    } else {
        (dest_dir, raw_output_name(archive, format))
    };
    let archive_mtime = fs::metadata(archive).ok().and_then(|m| m.modified().ok());
    let mut target = TreeTarget::new(root, job.in_place)?;
    let out = match target.prepare_member(
        &name,
        IncomingKind::File,
        archive_mtime,
        job.conflict_policy,
    )? {
        PreparedMember::Write(out) => out,
        PreparedMember::Skip { reason } => {
            eprintln!(
                "xc: {}: {reason}",
                target.final_root().join(&name).display()
            );
            return Ok(Outcome::Partial { skipped: 1 });
        }
    };
    let mut file = File::create(&out).map_err(|e| Error::io_path(&out, e))?;
    let mut buf = vec![0u8; job.buf_size];
    copy_member(&mut reader, &mut file, &mut buf)
        .map_err(|e| Error::corrupt(format!("{}: {e}", out.display())))?;
    file.sync_all().map_err(|e| Error::io_path(&out, e))?;
    drop(file);
    if !job.in_place {
        target.commit()?;
    }
    Ok(Outcome::Success)
}

fn raw_output_name(archive: &Path, format: Format) -> PathBuf {
    if archive == Path::new("-") {
        return PathBuf::from("data");
    }
    let name = archive.file_name().unwrap_or_else(|| OsStr::new("data"));
    let s = name.to_string_lossy();
    let stripped = match format.codec {
        Codec::Zstd => s.strip_suffix(".zst").unwrap_or(&s),
        Codec::Gzip => s
            .strip_suffix(".gz")
            .or_else(|| s.strip_suffix(".tgz"))
            .unwrap_or(&s),
        Codec::Xz => s.strip_suffix(".xz").unwrap_or(&s),
        Codec::Bzip2 => s
            .strip_suffix(".bz2")
            .or_else(|| s.strip_suffix(".tbz2"))
            .unwrap_or(&s),
        Codec::Lz4 => s
            .strip_suffix(".lz4")
            .or_else(|| s.strip_suffix(".tlz4"))
            .unwrap_or(&s),
        Codec::None => &s,
    };
    PathBuf::from(stripped)
}

fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        PathBuf::from(OsStr::from_bytes(bytes))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(bytes).as_ref())
    }
}
