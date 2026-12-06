//! Jobs: one request type per operation, run on a thread the engine owns or
//! on the caller's.
//!
//! A [`Request`] is plain data, so a GUI can persist its queue as JSON and
//! hand a request to an out-of-process worker (ADR 0001). [`Engine::start`]
//! checks the request, then runs it on its own thread and returns a
//! [`JobHandle`] to watch its events, cancel it and wait for its
//! [`Outcome`]. [`run`] runs a request on the current thread, for a caller
//! that is a job itself, such as the `xc` CLI.
//!
//! A path of `-` means standard input or standard output, as in the CLI.
//!
//! # Example
//!
//! Create an archive on the engine's thread, watching its events, then
//! extract it on the caller's.
//!
//! ```
//! use xc_core::job::{Create, Engine, Extract, Outcome, Request, Status};
//! use xc_core::progress::Event;
//! use xc_core::questions::OnConflict;
//!
//! let dir = tempfile::tempdir()?;
//! std::fs::write(dir.path().join("notes.txt"), "hello")?;
//! let archive = dir.path().join("notes.tar.zst");
//!
//! let engine = Engine::new();
//! let job = engine.start(Request::Create(Create {
//!     archive: archive.clone(),
//!     sources: vec![dir.path().join("notes.txt")],
//!     format: None, // from the extension
//!     level: None,
//!     overwrite: false,
//! }))?;
//! // The queue never blocks the job; `recv` returns None once it has ended.
//! while let Some(event) = job.events().recv() {
//!     if let Event::Finished(summary) = event {
//!         let _ = summary; // final counts, for a status line
//!     }
//! }
//! let result = job.wait();
//! assert_eq!(result.status, Status::Succeeded);
//!
//! // `run` starts a job and waits for its result.
//! let out = dir.path().join("out");
//! let result = engine.run(Request::Extract(Extract {
//!     archive,
//!     destination: out.clone(),
//!     conflicts: OnConflict::Fail,
//!     strip_components: dir.path().components().count() - 1,
//!     members: vec![],
//!     keep_going: false,
//! }));
//! assert!(matches!(result.into_outcome()?, Outcome::Extracted { entries: 1 }));
//! assert_eq!(std::fs::read_to_string(out.join("notes.txt"))?, "hello");
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

use crate::archive::{self, Format};
use crate::cancel::{self, CancelToken};
use crate::capabilities::Attribute;
use crate::capabilities::{self, Support};
use crate::codec::Filter;
use crate::diagnostics;
use crate::diagnostics::Warning;
use crate::entry::{self, EntryContent, Extractor, Kind, Restore};
use crate::error::Context;
use crate::progress::{self, Phase, Progress};
use crate::progress::{Event, Observer};
use crate::questions::{
    self, Answer, Asker, Conflict, ConflictKind, FileKind, FileState, Mailbox, OnConflict,
    QuestionId, QuestionKind, Resolution, Scope, Snapshot,
};
use crate::{Error, ErrorKind, ErrorReport, Result, Sink, tarball};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// Something for the engine to do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Request {
    /// Identify an archive and what can be done with it.
    Open(Open),
    /// List an archive's members.
    List(List),
    /// Extract an archive.
    Extract(Extract),
    /// Create an archive.
    Create(Create),
    /// Check an archive's integrity.
    Test(Test),
    /// Change an archive's members (not implemented yet).
    Edit(Edit),
    /// Rewrite an archive in another format.
    Convert(Convert),
    /// Compress one stream.
    Compress(Compress),
    /// Decompress one stream.
    Decompress(Decompress),
}

/// Identify an archive's format.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Open {
    /// The archive, or `-` for standard input.
    pub archive: PathBuf,
}

/// List an archive's members.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct List {
    /// The archive, or `-` for standard input.
    pub archive: PathBuf,
    /// Also write each member's name to standard output as it is read, one
    /// per line, with a `/` after directories.
    #[serde(default)]
    pub print_names: bool,
}

/// Extract an archive into a directory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Extract {
    /// The archive, or `-` for standard input.
    pub archive: PathBuf,
    /// The directory to extract into; created if missing.
    pub destination: PathBuf,
    /// What to do when something already exists where a member goes.
    #[serde(default)]
    pub conflicts: OnConflict,
    /// Leading path components to remove from each member's name.
    #[serde(default)]
    pub strip_components: usize,
    /// Extract only these members, and what is below them, by their names
    /// in the archive. Empty extracts everything.
    #[serde(default)]
    pub members: Vec<PathBuf>,
    /// Go on past a member that cannot be extracted, recording it in the
    /// result's `failed` list, so that the job ends [`Status::Partial`]
    /// rather than failed. Damage to the archive itself still ends the job.
    #[serde(default)]
    pub keep_going: bool,
}

/// Create an archive from files and directories.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Create {
    /// The archive to write, or `-` for standard output (only through [`run`]).
    pub archive: PathBuf,
    /// Files and directories to archive. Absolute paths are stored without
    /// their leading `/`.
    pub sources: Vec<PathBuf>,
    /// The format; by default, the one the archive's name implies.
    #[serde(default)]
    pub format: Option<Format>,
    /// The compression level; by default, the format's.
    #[serde(default)]
    pub level: Option<u32>,
    /// Replace an existing archive.
    #[serde(default)]
    pub overwrite: bool,
}

/// Read every member and check every checksum, writing nothing.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Test {
    /// The archive to read.
    pub archive: PathBuf,
}

/// Add members to an archive or remove them. Not implemented yet (backlog
/// CRT-4): starting it fails with `UnsupportedFormat`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edit {
    /// The archive to change.
    pub archive: PathBuf,
    #[serde(default)]
    /// Files and directories to add.
    pub add: Vec<PathBuf>,
    #[serde(default)]
    /// Member names to remove.
    pub remove: Vec<PathBuf>,
}

/// Rewrite an archive in another format.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Convert {
    /// The archive to read.
    pub archive: PathBuf,
    /// The archive to write.
    pub output: PathBuf,
    /// The output's format; by default, the one its name implies.
    #[serde(default)]
    pub format: Option<Format>,
    #[serde(default)]
    /// The compression level; by default, the format's.
    pub level: Option<u32>,
    #[serde(default)]
    /// Replace an existing output.
    pub overwrite: bool,
}

/// Compress one stream without wrapping it in an archive.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Compress {
    /// The file to compress, or `-` for standard input.
    pub input: PathBuf,
    /// The compressed file, or `-` for standard output (only through [`run`]).
    pub output: PathBuf,
    /// The codec; by default, the one the output's name implies.
    #[serde(default)]
    pub format: Option<Filter>,
    #[serde(default)]
    /// The compression level; by default, the codec's.
    pub level: Option<u32>,
    #[serde(default)]
    /// Replace an existing output.
    pub overwrite: bool,
}

/// Decompress one stream, detecting the codec from its contents.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decompress {
    /// The compressed file, or `-` for standard input.
    pub input: PathBuf,
    /// The decompressed file, or `-` for standard output (only through
    /// [`run`]).
    pub output: PathBuf,
    #[serde(default)]
    /// Replace an existing output.
    pub overwrite: bool,
}

/// A member, as a listing reports it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    /// The member's name in the archive.
    pub path: PathBuf,
    /// What the member is.
    pub kind: MemberKind,
    /// Its size in bytes; zero for anything but a file.
    pub size: u64,
    /// Its permission bits.
    pub mode: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
/// What a [`Member`] is.
pub enum MemberKind {
    /// A regular file.
    File,
    /// A directory.
    Directory,
    /// A symbolic link.
    Symlink {
        /// Where the link points.
        target: PathBuf,
    },
    /// Another name for an earlier member.
    Hardlink {
        /// The earlier member's name.
        target: PathBuf,
    },
    /// A device, FIFO or other entry xc does not extract.
    Other,
}

impl From<&Kind> for MemberKind {
    fn from(kind: &Kind) -> Self {
        match kind {
            Kind::File => Self::File,
            Kind::Directory => Self::Directory,
            Kind::Symlink(target) => Self::Symlink {
                target: target.clone(),
            },
            Kind::Hardlink(target) => Self::Hardlink {
                target: target.clone(),
            },
            Kind::Unsupported => Self::Other,
        }
    }
}

/// What a successful job did. API-7 extends it into a full result.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Outcome {
    /// The archive's format, and what can be done with it
    /// ([`capabilities::of_archive`]).
    Opened {
        /// The format, from the archive's contents.
        format: Format,
        /// Whether the archive is a regular file.
        seekable: bool,
        /// What can be done with it.
        support: Box<Support>,
    },
    /// The archive was listed.
    Listed {
        /// Every member, in archive order.
        members: Vec<Member>,
    },
    /// The archive was extracted.
    Extracted {
        /// Members extracted.
        entries: u64,
    },
    /// The archive was created.
    Created {
        /// The format written.
        format: Format,
    },
    /// The archive was read in full and every checksum matched.
    Tested {
        /// Members checked.
        entries: u64,
    },
    /// The archive was rewritten.
    Converted {
        /// The format written.
        format: Format,
        /// Members read from the original.
        entries: u64,
    },
    /// The stream was compressed.
    Compressed {
        /// The codec used.
        format: Filter,
    },
    /// The stream was decompressed.
    Decompressed {
        /// The codec detected.
        format: Filter,
    },
}

impl Request {
    /// Check the request without touching the filesystem. [`Engine::start`]
    /// does this before it starts a job.
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Create(create) => {
                if create.sources.is_empty() {
                    return Err(Error::invalid_request("no archive inputs"));
                }
                archive_format(create.format, &create.archive)?.check_create(create.level)
            }
            Self::Convert(convert) => {
                archive_format(convert.format, &convert.output)?.check_create(convert.level)
            }
            Self::Compress(compress) => {
                let filter = stream_format(compress.format, &compress.output)?;
                filter.check_available()?;
                filter.check_level(compress.level)
            }
            Self::Edit(_) => Err(Error::unsupported_format(
                "editing archives is not implemented yet",
            )),
            Self::Open(_)
            | Self::List(_)
            | Self::Extract(_)
            | Self::Test(_)
            | Self::Decompress(_) => Ok(()),
        }
    }
}

impl Request {
    /// Whether the job may ask its caller questions, which only a job
    /// started with [`Engine::start`] can answer.
    pub fn asks_questions(&self) -> bool {
        matches!(self, Self::Extract(extract) if extract.conflicts == OnConflict::Ask)
    }

    /// Whether the job writes to standard output: a path of `-` for its
    /// output, or a listing printed as it reads.
    pub fn writes_stdout(&self) -> bool {
        let dash = |path: &Path| path == Path::new("-");
        match self {
            Self::List(list) => list.print_names,
            Self::Create(create) => dash(&create.archive),
            Self::Convert(convert) => dash(&convert.output),
            Self::Compress(compress) => dash(&compress.output),
            Self::Decompress(decompress) => dash(&decompress.output),
            Self::Open(_) | Self::Extract(_) | Self::Test(_) | Self::Edit(_) => false,
        }
    }
}

fn archive_format(format: Option<Format>, path: &Path) -> Result<Format> {
    format.or_else(|| Format::from_path(path)).ok_or_else(|| {
        Error::invalid_request(
            "unknown archive suffix; specify --format or use xc compress for a raw stream",
        )
    })
}

fn stream_format(format: Option<Filter>, path: &Path) -> Result<Filter> {
    format
        .or_else(|| Filter::from_suffix(path))
        .filter(|filter| *filter != Filter::None)
        .ok_or_else(|| Error::invalid_request("unknown compression suffix; specify --format"))
}

/// Standard output as a job sees it. A job writes there for a path of `-`.
pub struct Stdout<'a> {
    /// Where the bytes go.
    pub writer: &'a mut dyn Write,
    /// The device and inode behind it, when it is a file, so that a job
    /// does not archive its own output.
    pub file: Option<(u64, u64)>,
}

pub(crate) const NO_ANSWERS: &str =
    "this request asks questions, which only a job started with Engine::start can answer";

pub(crate) const NO_STDOUT: &str =
    "this job has no standard output; give a file, or run it with job::run";

/// Where a job writes `path`: standard output for `-`, when the caller gave
/// it one.
fn sink<'s>(stdout: &'s mut Option<&mut Stdout<'_>>, path: &'s Path) -> Result<Sink<'s>> {
    if path != Path::new("-") {
        return Ok(Sink::File(path));
    }
    let stdout = stdout
        .as_deref_mut()
        .ok_or_else(|| Error::invalid_request(NO_STDOUT))?;
    Ok(Sink::Stream {
        writer: &mut *stdout.writer,
        file: stdout.file,
    })
}

/// Run `request` on the current thread, reporting to `progress`. Cancel it
/// with the token current on this thread ([`cancel::scope`]). `stdout` is
/// where the job writes for a path of `-`; without it such a request fails.
/// `run` validates the request first.
pub fn run(
    request: &Request,
    stdout: Option<&mut Stdout<'_>>,
    progress: &Progress,
) -> Result<Outcome> {
    if request.asks_questions() {
        return Err(Error::invalid_request(NO_ANSWERS));
    }
    let mut ledger = Ledger::default();
    let outcome = run_recording(request, stdout, progress, None, &mut ledger)?;
    if !ledger.failed.is_empty() {
        return Err(partial_error(&ledger.failed));
    }
    Ok(outcome)
}

/// What a job records about its entries and outputs as it runs.
#[derive(Default)]
struct Ledger {
    written: Vec<PathBuf>,
    skipped: Vec<EntryReport>,
    failed: Vec<EntryReport>,
}

impl Ledger {
    fn wrote(&mut self, path: &Path) {
        if path != Path::new("-") {
            self.written.push(path.to_owned());
        }
    }
}

fn run_recording(
    request: &Request,
    mut stdout: Option<&mut Stdout<'_>>,
    progress: &Progress,
    asker: Option<&Asker>,
    ledger: &mut Ledger,
) -> Result<Outcome> {
    request.validate()?;
    match request {
        Request::Open(open) => {
            let opened = capabilities::of_archive(&open.archive)?;
            Ok(Outcome::Opened {
                format: opened.format,
                seekable: opened.seekable,
                support: Box::new(opened.support),
            })
        }
        Request::List(list) => {
            let mut members = Vec::new();
            let mut names = match (list.print_names, stdout) {
                (false, _) => None,
                (true, Some(stdout)) => Some(stdout),
                (true, None) => return Err(Error::invalid_request(NO_STDOUT)),
            };
            read_members(&list.archive, progress, |entry, _| {
                if let Some(stdout) = names.as_deref_mut() {
                    entry::write_name(
                        &mut *stdout.writer,
                        &entry.path,
                        matches!(entry.kind, Kind::Directory),
                    )?;
                }
                members.push(Member {
                    path: entry.path.clone(),
                    kind: MemberKind::from(&entry.kind),
                    size: entry.size,
                    mode: entry.mode,
                });
                Ok(())
            })?;
            if let Some(stdout) = names {
                stdout.writer.flush()?;
            }
            Ok(Outcome::Listed { members })
        }
        Request::Extract(extract) => {
            let entries = extract_into(
                &extract.archive,
                &extract.destination,
                Selection {
                    conflicts: extract.conflicts,
                    strip: extract.strip_components,
                    members: &extract.members,
                    keep_going: extract.keep_going,
                },
                progress,
                asker,
                ledger,
            )?;
            Ok(Outcome::Extracted { entries })
        }
        Request::Test(test) => {
            let entries = read_members(&test.archive, progress, |_, data| {
                io::copy(data, &mut io::sink())?;
                Ok(())
            })?;
            Ok(Outcome::Tested { entries })
        }
        Request::Create(create) => {
            let format = archive_format(create.format, &create.archive)?;
            let roots = tarball::source_roots(create.sources.iter().cloned())?;
            format.create(
                sink(&mut stdout, &create.archive)?,
                create.level,
                roots,
                create.overwrite,
                progress,
            )?;
            ledger.wrote(&create.archive);
            Ok(Outcome::Created { format })
        }
        Request::Convert(convert) => {
            let format = archive_format(convert.format, &convert.output)?;
            // Stage the members on disk, then create from them (CRT-5 will
            // stream from one format to the other).
            let staging = tempfile::tempdir().context("creating a staging directory")?;
            let entries = extract_into(
                &convert.archive,
                staging.path(),
                Selection::default(),
                &Progress::default(),
                None,
                &mut Ledger::default(),
            )?;
            let mut tops = fs::read_dir(staging.path())?
                .map(|entry| Ok(entry?.path()))
                .collect::<Result<Vec<_>>>()?;
            tops.sort();
            if tops.is_empty() {
                return Err(Error::invalid_request(
                    "the archive has no members to convert",
                ));
            }
            // Each staged top-level entry keeps its own name as a member.
            let roots = tops.into_iter().map(|disk| {
                let name = PathBuf::from(disk.file_name().expect("a directory entry"));
                (disk, name)
            });
            format.create(
                sink(&mut stdout, &convert.output)?,
                convert.level,
                roots,
                convert.overwrite,
                progress,
            )?;
            ledger.wrote(&convert.output);
            Ok(Outcome::Converted { format, entries })
        }
        Request::Compress(compress) => {
            let format = stream_format(compress.format, &compress.output)?;
            compress_stream(compress, format, &mut stdout, progress)?;
            ledger.wrote(&compress.output);
            Ok(Outcome::Compressed { format })
        }
        Request::Decompress(decompress) => {
            let format = decompress_stream(decompress, &mut stdout, progress)?;
            ledger.wrote(&decompress.output);
            Ok(Outcome::Decompressed { format })
        }
        Request::Edit(_) => unreachable!("validation refuses edits"),
    }
}

/// Visit every member, reporting one entry per member. Returns the number of
/// members.
fn read_members(
    archive: &Path,
    progress: &Progress,
    mut visitor: impl FnMut(&entry::Entry, &mut dyn EntryContent) -> Result<()>,
) -> Result<u64> {
    progress.begin(None, Phase::Reading);
    let mut entries = 0;
    archive::visit(archive, |entry, data| {
        progress.file(&entry.path, Some(entry.size));
        visitor(entry, data)?;
        progress.file_done();
        entries += 1;
        Ok(())
    })?;
    progress.finish();
    Ok(entries)
}

/// Which members to extract, and how.
#[derive(Default)]
struct Selection<'a> {
    conflicts: OnConflict,
    strip: usize,
    members: &'a [PathBuf],
    keep_going: bool,
}

impl Selection<'_> {
    fn includes(&self, member: &Path) -> bool {
        self.members.is_empty() || self.members.iter().any(|name| member.starts_with(name))
    }
}

/// Whether a failure extracting one member must end the job even when it
/// was asked to keep going: the archive itself is damaged, the job was
/// cancelled, or every later member would fail the same way.
fn ends_the_job(error: &Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::Cancelled
            | ErrorKind::Corrupt { .. }
            | ErrorKind::Truncated
            | ErrorKind::NotAnArchive
            | ErrorKind::NoSpace
            | ErrorKind::Other
    )
}

/// Extract the selected members of `archive` into `destination`. Returns the
/// number extracted.
fn extract_into(
    archive: &Path,
    destination: &Path,
    selection: Selection<'_>,
    progress: &Progress,
    asker: Option<&Asker>,
    ledger: &mut Ledger,
) -> Result<u64> {
    fs::create_dir_all(destination)?;
    // `Fail` lets the extractor refuse existing files with its own message.
    // Every other policy replaces at the extractor, after the resolver has
    // decided which entries to write and where.
    let fail = selection.conflicts == OnConflict::Fail;
    let mut extractor = Extractor::new(destination, !fail, false, selection.strip)?;
    let mut resolver = (!matches!(selection.conflicts, OnConflict::Fail | OnConflict::Replace))
        .then(|| Resolver::new(selection.conflicts, asker));
    progress.begin(None, Phase::Extracting);
    let mut entries = 0;
    archive::visit(archive, |entry, data| {
        if !selection.includes(&entry.path) {
            return Ok(());
        }
        progress.file(&entry.path, Some(entry.size));
        let placed;
        let entry = match resolver.as_mut() {
            None => entry,
            Some(resolver) => match resolver.place(destination, selection.strip, entry)? {
                Placement::Write(moved) => {
                    placed = moved;
                    placed.as_ref().unwrap_or(entry)
                }
                Placement::Skip(reason) => {
                    ledger.skipped.push(EntryReport {
                        path: entry.path.clone(),
                        reason: ErrorReport::from(&reason.at_member(&entry.path)),
                    });
                    progress.file_skipped();
                    return Ok(());
                }
            },
        };
        match extractor.entry_with(entry, data, Restore::default()) {
            Ok(()) => {
                entries += 1;
                progress.file_done();
            }
            Err(error) if selection.keep_going && !ends_the_job(&error) => {
                let error = error.at_member(&entry.path);
                ledger.failed.push(EntryReport {
                    path: entry.path.clone(),
                    reason: ErrorReport::from(&error),
                });
                progress.file_failed();
            }
            Err(error) => return Err(error.at_member(&entry.path)),
        }
        Ok(())
    })?;
    extractor.finish()?;
    if entries > 0 {
        ledger.wrote(destination);
    }
    progress.finish();
    Ok(entries)
}

/// Where an entry goes, after conflicts are settled.
enum Placement {
    /// Write it; under another name when given one.
    Write(Option<entry::Entry>),
    /// Leave it out, for this reason.
    Skip(Error),
}

/// A resolution that settles later conflicts of the same kind.
struct Remembered {
    kind: ConflictKind,
    /// The directory it applies to, or none for the whole job.
    directory: Option<PathBuf>,
    resolution: Resolution,
}

/// Settles conflicts during one extraction: by policy, by a remembered
/// answer, or by asking.
struct Resolver<'a> {
    policy: OnConflict,
    asker: Option<&'a Asker>,
    remembered: Vec<Remembered>,
    /// Destination paths written under another name, so that what is below
    /// a renamed directory follows it.
    renames: Vec<(PathBuf, PathBuf)>,
}

impl<'a> Resolver<'a> {
    fn new(policy: OnConflict, asker: Option<&'a Asker>) -> Self {
        Self {
            policy,
            asker,
            remembered: Vec::new(),
            renames: Vec::new(),
        }
    }

    fn renamed(&self, path: PathBuf) -> PathBuf {
        for (from, to) in self.renames.iter().rev() {
            if let Ok(rest) = path.strip_prefix(from) {
                return to.join(rest);
            }
        }
        path
    }

    /// Decide where `entry` goes in `root`.
    fn place(&mut self, root: &Path, strip: usize, entry: &entry::Entry) -> Result<Placement> {
        // A name the extractor will refuse or ignore needs no decision.
        let Ok(Some(original)) = entry::stripped(&entry.path, strip) else {
            return Ok(Placement::Write(None));
        };
        if original.as_os_str().is_empty() {
            return Ok(Placement::Write(None));
        }
        let mut path = self.renamed(original.clone());
        let incoming = FileState {
            kind: match entry.kind {
                Kind::File | Kind::Hardlink(_) => FileKind::File,
                Kind::Directory => FileKind::Directory,
                Kind::Symlink(_) => FileKind::Symlink,
                Kind::Unsupported => FileKind::Other,
            },
            size: entry.size,
            modified: entry.mtime.map(Into::into),
        };
        loop {
            let Some(existing) = Snapshot::of(&root.join(&path))? else {
                break;
            };
            if existing.state.kind == FileKind::Directory && incoming.kind == FileKind::Directory {
                break;
            }
            let conflict = Conflict {
                path: path.clone(),
                existing: existing.state,
                incoming,
                keep_both_name: questions::keep_both_name(root, &path),
            };
            let directory = path.parent().map(Path::to_owned).unwrap_or_default();
            let Some(resolution) = self.resolve(root, &conflict, &directory, existing)? else {
                // What was there changed while the question waited: ask
                // again about what is there now.
                continue;
            };
            match resolution {
                Resolution::Replace => break,
                Resolution::Skip => return Ok(Placement::Skip(kept(&path))),
                Resolution::ReplaceIfNewer => match (incoming.modified, existing.state.modified) {
                    (Some(new), Some(old)) if new > old => break,
                    _ => {
                        return Ok(Placement::Skip(Error::new(
                            ErrorKind::Conflict,
                            format!(
                                "{} is at least as new as the entry; kept it",
                                path.display()
                            ),
                        )));
                    }
                },
                Resolution::KeepBoth => {
                    self.renames.push((path, conflict.keep_both_name.clone()));
                    path = conflict.keep_both_name;
                    break;
                }
                Resolution::Rename { name } => {
                    let renamed = directory.join(name);
                    self.renames.push((path, renamed.clone()));
                    // The new name may be taken too: check it again.
                    path = renamed;
                }
                Resolution::Cancel => {
                    return Err(Error::new(
                        ErrorKind::Cancelled,
                        "cancelled in answer to a conflict",
                    ));
                }
            }
        }
        if path == original {
            return Ok(Placement::Write(None));
        }
        // Keep the components the extractor strips, so that it arrives at
        // the new name.
        let prefix: PathBuf = entry
            .path
            .components()
            .filter(|component| matches!(component, std::path::Component::Normal(_)))
            .take(strip)
            .collect();
        let mut moved = entry.clone();
        moved.path = prefix.join(&path);
        if let Kind::Hardlink(target) = &entry.kind {
            if let Ok(Some(stripped)) = entry::stripped(target, strip) {
                moved.kind = Kind::Hardlink(prefix.join(self.renamed(stripped)));
            }
        }
        Ok(Placement::Write(Some(moved)))
    }

    /// The resolution for `conflict`: the policy's, a remembered one, or
    /// the caller's answer. None when what exists changed while the
    /// question waited.
    fn resolve(
        &mut self,
        root: &Path,
        conflict: &Conflict,
        directory: &Path,
        existing: Snapshot,
    ) -> Result<Option<Resolution>> {
        let resolution = match self.policy {
            OnConflict::Fail | OnConflict::Replace => Resolution::Replace,
            OnConflict::Skip => Resolution::Skip,
            OnConflict::KeepBoth => Resolution::KeepBoth,
            OnConflict::ReplaceIfNewer => Resolution::ReplaceIfNewer,
            OnConflict::Ask => {
                let kind = conflict.kind();
                if let Some(remembered) = self.remembered.iter().rev().find(|remembered| {
                    remembered.kind == kind
                        && remembered
                            .directory
                            .as_deref()
                            .is_none_or(|remembered| remembered == directory)
                }) {
                    return Ok(Some(remembered.resolution.clone()));
                }
                let asker = self
                    .asker
                    .ok_or_else(|| Error::invalid_request(NO_ANSWERS))?;
                let Some(answer) = asker.ask(QuestionKind::Conflict(conflict.clone()))? else {
                    // Timed out: keep what exists.
                    return Ok(Some(Resolution::Skip));
                };
                let Answer::Conflict { resolution, scope } = answer else {
                    unreachable!("the mailbox only accepts answers that fit");
                };
                // The answer is about what the question described.
                if Snapshot::of(&root.join(&conflict.path))? != Some(existing) {
                    return Ok(None);
                }
                if scope != Scope::Item && resolution != Resolution::Cancel {
                    self.remembered.push(Remembered {
                        kind,
                        directory: (scope == Scope::Directory).then(|| directory.to_owned()),
                        resolution: resolution.clone(),
                    });
                }
                resolution
            }
        };
        Ok(Some(resolution))
    }
}

fn kept(path: &Path) -> Error {
    Error::new(
        ErrorKind::Conflict,
        format!("{} already exists; kept it", path.display()),
    )
}

fn compress_stream(
    request: &Compress,
    filter: Filter,
    stdout: &mut Option<&mut Stdout<'_>>,
    progress: &Progress,
) -> Result<()> {
    let stdin = request.input == Path::new("-");
    let mut file = if stdin {
        None
    } else {
        Some(
            File::open(&request.input)
                .with_context(|| format!("opening {}", request.input.display()))?,
        )
    };
    let original = file
        .as_ref()
        .map(File::metadata)
        .transpose()?
        .filter(fs::Metadata::is_file);
    let total = original.as_ref().map(fs::Metadata::len);
    progress.start(total);
    progress.file(
        if stdin {
            Path::new("stdin")
        } else {
            &request.input
        },
        total,
    );
    crate::write_output(
        sink(stdout, &request.output)?,
        request.overwrite,
        |writer| {
            filter.encode(
                progress.writer(writer),
                request.level,
                |writer| {
                    match (file.as_mut(), original.as_ref()) {
                        (Some(file), Some(meta)) => {
                            let size = meta.len();
                            let copied =
                                crate::copy(&mut progress.reader((&mut *file).take(size)), writer)?;
                            if copied != size || !entry::unchanged_file(meta, &file.metadata()?) {
                                return Err(Error::source_changed(
                                    "input changed while compressing",
                                ));
                            }
                        }
                        (Some(file), None) => {
                            crate::copy(&mut progress.reader(file), writer)?;
                        }
                        (None, _) => {
                            crate::copy(&mut progress.reader(io::stdin().lock()), writer)?;
                        }
                    }
                    progress.file_done();
                    Ok(())
                },
                || progress.phase(Phase::FinishingCompression),
            )
        },
    )?;
    progress.finish();
    Ok(())
}

fn decompress_stream(
    request: &Decompress,
    stdout: &mut Option<&mut Stdout<'_>>,
    progress: &Progress,
) -> Result<Filter> {
    let total = (request.input != Path::new("-"))
        .then(|| fs::metadata(&request.input).ok())
        .flatten()
        .filter(fs::Metadata::is_file)
        .map(|meta| meta.len());
    let input = progress.reader(crate::open_input(&request.input)?);
    let (prefix, reader) = crate::probe(input)?;
    let filter = Filter::detect(&prefix);
    if filter == Filter::None {
        return Err(Error::new(
            ErrorKind::NotAnArchive,
            "unrecognized compression stream",
        ));
    }
    progress.begin(total, Phase::Decompressing);
    progress.file(&request.input, total);
    let mut reader = filter.reader(reader)?;
    crate::write_output(
        sink(stdout, &request.output)?,
        request.overwrite,
        |writer| {
            crate::copy(&mut reader, &mut progress.writer(writer))?;
            Ok(())
        },
    )?;
    progress.file_done();
    progress.finish();
    Ok(filter)
}

/// Identifies a job within its engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct JobId(pub u64);

/// Starts jobs, each on its own thread.
#[derive(Debug, Default)]
pub struct Engine {
    next_id: AtomicU64,
    temp: crate::browse::TempArea,
}

impl Engine {
    /// An engine with no jobs, whose temporary copies go to
    /// [`TempArea::default_location`](crate::browse::TempArea::default_location).
    pub fn new() -> Self {
        Self::default()
    }

    /// An engine whose temporary copies of members go to `temp`.
    pub fn with_temp_area(temp: crate::browse::TempArea) -> Self {
        Self {
            next_id: AtomicU64::new(0),
            temp,
        }
    }

    /// Where this engine's temporary copies of members go, for
    /// [`ArchiveIndex::extract_to_temp`](crate::browse::ArchiveIndex::extract_to_temp).
    pub fn temp_area(&self) -> &crate::browse::TempArea {
        &self.temp
    }

    /// Check `request` and start it on a new thread. An invalid request
    /// fails here, before any I/O, and starts nothing. The engine does not
    /// write to the process's standard output, so a request that would
    /// fails too; [`run`] such a request with the output it should use.
    pub fn start(&self, request: Request) -> Result<JobHandle> {
        self.start_with(request, questions::Options::default())
    }

    /// [`start`](Self::start), with `options` for the questions the job
    /// asks.
    pub fn start_with(&self, request: Request, options: questions::Options) -> Result<JobHandle> {
        request.validate()?;
        if request.writes_stdout() {
            return Err(Error::invalid_request(NO_STDOUT));
        }
        let id = JobId(self.next_id.fetch_add(1, Ordering::Relaxed) + 1);
        let token = CancelToken::new();
        let (sender, events) = progress::channel();
        let job_token = token.clone();
        let mailbox = Arc::new(Mailbox::default());
        let job_mailbox = mailbox.clone();
        let thread = thread::Builder::new()
            .name(format!("xc-job-{}", id.0))
            .spawn(move || {
                let started = Instant::now();
                let recorder = Arc::new(Recorder::new(Arc::new(sender)));
                let progress = Progress::new(recorder.clone());
                let warnings = progress.clone();
                let asker = Asker::new(job_mailbox, recorder.clone(), options);
                let mut ledger = Ledger::default();
                let outcome = diagnostics::scope(
                    move |warning: &diagnostics::Warning| warnings.warn(warning.clone()),
                    || {
                        cancel::scope(&job_token, || {
                            run_recording(&request, None, &progress, Some(&asker), &mut ledger)
                        })
                    },
                );
                JobResult::new(&request, outcome, ledger, &recorder, started.elapsed())
            })
            .context("starting a job thread")?;
        Ok(JobHandle::new(
            id,
            events,
            JobControl::new(Local { token, mailbox }),
            thread,
        ))
    }

    /// Start `request` and wait for its result: the blocking form of
    /// [`start`](Self::start). A request that cannot start is a failed
    /// result, and so is one that asks questions, which nobody could
    /// answer.
    pub fn run(&self, request: Request) -> JobResult {
        let started = if request.asks_questions() {
            Err(Error::invalid_request(NO_ANSWERS))
        } else {
            self.start(request.clone())
        };
        match started {
            Ok(job) => job.wait(),
            Err(error) => JobResult::failure(&error),
        }
    }
}

/// What a caller can do to a running job, however it runs: in this
/// process or in a worker (`crate::worker`).
pub(crate) trait Control: Send + Sync {
    fn cancel(&self);
    fn answer(&self, id: QuestionId, answer: Answer) -> Result<()>;
    /// Nobody holds the job's handle or a [`JobControl`] any more, so
    /// nobody can answer its questions.
    fn close(&self);
}

/// A job on a thread of this process.
struct Local {
    token: CancelToken,
    mailbox: Arc<Mailbox>,
}

impl Control for Local {
    fn cancel(&self) {
        self.token.cancel();
    }

    fn answer(&self, id: QuestionId, answer: Answer) -> Result<()> {
        self.mailbox.answer(id, answer)
    }

    fn close(&self) {
        self.mailbox.close();
    }
}

struct Closer(Box<dyn Control>);

impl Drop for Closer {
    fn drop(&mut self) {
        self.0.close();
    }
}

/// Cancels a job and answers its questions from any thread, for a caller
/// whose thread that waits for the job is not the one that shows its
/// questions. Clones control the same job.
#[derive(Clone)]
pub struct JobControl(Arc<Closer>);

impl JobControl {
    pub(crate) fn new(control: impl Control + 'static) -> Self {
        Self(Arc::new(Closer(Box::new(control))))
    }

    /// Ask the job to stop. It stops within 250 ms and its result's status
    /// is [`Status::Cancelled`].
    pub fn cancel(&self) {
        self.0.0.cancel();
    }

    /// Answer the question `id`, which the job asked in an
    /// [`Event::Question`]. Fails with `InvalidRequest` when that question
    /// is not waiting, or the answer does not fit it; the question then
    /// stays open.
    pub fn answer(&self, id: QuestionId, answer: Answer) -> Result<()> {
        self.0.0.answer(id, answer)
    }
}

/// A running job.
pub struct JobHandle {
    id: JobId,
    events: progress::Receiver,
    control: JobControl,
    thread: thread::JoinHandle<JobResult>,
}

impl JobHandle {
    pub(crate) fn new(
        id: JobId,
        events: progress::Receiver,
        control: JobControl,
        thread: thread::JoinHandle<JobResult>,
    ) -> Self {
        Self {
            id,
            events,
            control,
            thread,
        }
    }

    /// The job's ID within its engine.
    pub fn id(&self) -> JobId {
        self.id
    }

    /// The job's progress events (see `docs/events.md`). Reading them is
    /// optional; a job never waits for its reader.
    pub fn events(&self) -> &progress::Receiver {
        &self.events
    }

    /// Ask the job to stop. It stops within 250 ms and its result's status
    /// is [`Status::Cancelled`].
    pub fn cancel(&self) {
        self.control.cancel();
    }

    /// Answer the question `id`; see [`JobControl::answer`].
    pub fn answer(&self, id: QuestionId, answer: Answer) -> Result<()> {
        self.control.answer(id, answer)
    }

    /// A control for the job that another thread can keep.
    pub fn control(&self) -> JobControl {
        self.control.clone()
    }

    /// Whether the job has finished.
    pub fn is_finished(&self) -> bool {
        self.thread.is_finished()
    }

    /// Wait for the job to end and take its result. Once the handle and
    /// every [`JobControl`] are gone, nobody can answer questions: a
    /// question still waiting, or asked later, ends the job as cancelled.
    /// The same holds for a dropped handle; otherwise a dropped job runs
    /// on.
    pub fn wait(self) -> JobResult {
        let Self {
            thread, control, ..
        } = self;
        drop(control);
        thread.join().unwrap_or_else(|_| {
            JobResult::failure(&Error::new(ErrorKind::Other, "the job panicked"))
        })
    }
}

/// How a job ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// Everything asked for was done.
    Succeeded,
    /// The job ran to the end but some entries failed; see
    /// [`JobResult::failed`]. Never a success.
    Partial,
    /// The job was cancelled.
    Cancelled,
    /// The job stopped on an error; see [`JobResult::error`].
    Failed,
}

/// An entry the job left out or could not process, and why.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EntryReport {
    /// The member's name in the archive, or the source path.
    pub path: PathBuf,
    /// Why.
    pub reason: ErrorReport,
}

/// Something the format could not keep, so the result differs from its
/// source.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "limitation", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Limitation {
    /// The archive format does not store this kind of metadata.
    NotStored {
        /// The metadata not kept.
        attribute: Attribute,
        /// The format that cannot keep it.
        format: Format,
    },
}

/// Everything a job did, for a summary, a history list, "show in folder" or
/// "retry failed". Serializable, so a worker can send it and a GUI can keep
/// it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JobResult {
    /// How the job ended.
    pub status: Status,
    /// What the job did; present unless it failed or was cancelled.
    pub outcome: Option<Outcome>,
    /// Why it failed or stopped; present when it failed or was cancelled.
    pub error: Option<ErrorReport>,
    /// Entries done: files archived, members read or extracted. Failed
    /// entries are not counted.
    pub entries: u64,
    /// Payload bytes read: source files when creating or compressing, the
    /// compressed stream when decompressing. Zero for jobs that read an
    /// archive's members, which do not count bytes yet.
    pub bytes_in: u64,
    /// Archive or stream bytes written.
    pub bytes_out: u64,
    /// `bytes_out / bytes_in`, when both are known.
    pub ratio: Option<f64>,
    /// How long the job ran.
    pub duration: Duration,
    /// Files and directories the job published: the archive or stream it
    /// wrote, or the destination it extracted into. Standard output is not
    /// listed.
    pub written: Vec<PathBuf>,
    /// Entries the job left out by choice, such as an existing file kept
    /// in answer to a question.
    pub skipped: Vec<EntryReport>,
    /// Entries that failed while the job went on (`keep_going`).
    pub failed: Vec<EntryReport>,
    /// Every warning the job reported, in order.
    pub warnings: Vec<Warning>,
    /// What the output format could not keep.
    pub limitations: Vec<Limitation>,
}

impl JobResult {
    /// The result of a job that ended with `error` before doing anything.
    pub(crate) fn failure(error: &Error) -> Self {
        let status = if error.is_cancelled() {
            Status::Cancelled
        } else {
            Status::Failed
        };
        Self {
            error: Some(ErrorReport::from(error)),
            ..Self::empty(status)
        }
    }

    fn empty(status: Status) -> Self {
        Self {
            status,
            outcome: None,
            error: None,
            entries: 0,
            bytes_in: 0,
            bytes_out: 0,
            ratio: None,
            duration: Duration::ZERO,
            written: Vec::new(),
            skipped: Vec::new(),
            failed: Vec::new(),
            warnings: Vec::new(),
            limitations: Vec::new(),
        }
    }

    fn new(
        request: &Request,
        outcome: Result<Outcome>,
        ledger: Ledger,
        recorder: &Recorder,
        duration: Duration,
    ) -> Self {
        let tally = recorder.tally();
        let (status, outcome, error) = match outcome {
            Ok(outcome) if ledger.failed.is_empty() => (Status::Succeeded, Some(outcome), None),
            Ok(outcome) => (Status::Partial, Some(outcome), None),
            Err(error) if error.is_cancelled() => {
                (Status::Cancelled, None, Some(ErrorReport::from(&error)))
            }
            Err(error) => (Status::Failed, None, Some(ErrorReport::from(&error))),
        };
        let limitations = match (&outcome, request) {
            (Some(Outcome::Created { format } | Outcome::Converted { format, .. }), _) => {
                let kept = format
                    .support_with(&capabilities::Build::compiled())
                    .write_metadata;
                [
                    Attribute::Mode,
                    Attribute::ModifiedTime,
                    Attribute::Owner,
                    Attribute::Symlinks,
                    Attribute::Hardlinks,
                ]
                .into_iter()
                .filter(|attribute| !kept.contains(attribute))
                .map(|attribute| Limitation::NotStored {
                    attribute,
                    format: *format,
                })
                .collect()
            }
            _ => Vec::new(),
        };
        Self {
            status,
            outcome,
            error,
            entries: tally.entries,
            bytes_in: tally.input,
            bytes_out: tally.output,
            ratio: (tally.input != 0 && tally.output != 0)
                .then(|| tally.output as f64 / tally.input as f64),
            duration,
            written: ledger.written,
            skipped: ledger.skipped,
            failed: ledger.failed,
            warnings: tally.warnings,
            limitations,
        }
    }

    /// Whether everything asked for was done.
    pub fn succeeded(&self) -> bool {
        self.status == Status::Succeeded
    }

    /// The outcome of a job that succeeded, or an error: the job's own,
    /// or for a partial result one of the kind of its first failed entry.
    pub fn into_outcome(self) -> Result<Outcome> {
        match (self.status, self.outcome, self.error) {
            (Status::Succeeded, Some(outcome), _) => Ok(outcome),
            (Status::Partial, _, _) => Err(partial_error(&self.failed)),
            (_, _, Some(error)) => Err(error.to_error()),
            (status, ..) => Err(Error::new(
                ErrorKind::Other,
                format!("a {status:?} job result without its details"),
            )),
        }
    }

    /// A request that does what `request`, the request that produced this
    /// result, left undone: the failed members again for a partial
    /// extraction, or the whole request again after a failure or
    /// cancellation. None when the job succeeded.
    pub fn retry(&self, request: &Request) -> Option<Request> {
        match (self.status, request) {
            (Status::Succeeded, _) => None,
            (Status::Partial, Request::Extract(extract)) => Some(Request::Extract(Extract {
                members: self.failed.iter().map(|entry| entry.path.clone()).collect(),
                ..extract.clone()
            })),
            _ => Some(request.clone()),
        }
    }
}

/// The error a partial job amounts to.
fn partial_error(failed: &[EntryReport]) -> Error {
    let first = &failed[0];
    Error::new(
        first.reason.kind.clone(),
        format!(
            "{} {} could not be processed; the first, {}: {}",
            failed.len(),
            if failed.len() == 1 {
                "entry"
            } else {
                "entries"
            },
            first.path.display(),
            first.reason.message
        ),
    )
}

/// Counters a job's result needs, taken from its events on the way to the
/// caller's observer.
#[derive(Default)]
struct Tally {
    entries: u64,
    input: u64,
    output: u64,
    warnings: Vec<Warning>,
}

struct Recorder {
    forward: Arc<dyn Observer>,
    tally: Mutex<Tally>,
}

impl Recorder {
    fn new(forward: Arc<dyn Observer>) -> Self {
        Self {
            forward,
            tally: Mutex::default(),
        }
    }

    fn tally(&self) -> Tally {
        std::mem::take(&mut *self.tally.lock().unwrap_or_else(|p| p.into_inner()))
    }
}

impl Observer for Recorder {
    fn event(&self, event: Event) {
        {
            let mut tally = self.tally.lock().unwrap_or_else(|p| p.into_inner());
            match &event {
                Event::EntryFinished {
                    outcome: progress::EntryOutcome::Done,
                    ..
                } => tally.entries += 1,
                Event::Bytes { input, output } => {
                    tally.input = *input;
                    tally.output = *output;
                }
                Event::Warning(warning) => tally.warnings.push(warning.clone()),
                Event::Finished(summary) => {
                    tally.input = summary.input;
                    tally.output = summary.output;
                }
                _ => {}
            }
        }
        self.forward.event(event);
    }
}
