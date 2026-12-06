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

use crate::archive::{self, Format};
use crate::cancel::{self, CancelToken};
use crate::capabilities::{self, Support};
use crate::codec::Filter;
use crate::diagnostics;
use crate::entry::{self, EntryContent, Extractor, Kind, Restore};
use crate::error::Context;
use crate::progress::{self, Phase, Progress};
use crate::{Error, ErrorKind, Result, Sink, tarball};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;

/// Something for the engine to do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Request {
    Open(Open),
    List(List),
    Extract(Extract),
    Create(Create),
    Test(Test),
    Edit(Edit),
    Convert(Convert),
    Compress(Compress),
    Decompress(Decompress),
}

/// Identify an archive's format.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Open {
    pub archive: PathBuf,
}

/// List an archive's members.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct List {
    pub archive: PathBuf,
    /// Also write each member's name to standard output as it is read, one
    /// per line, with a `/` after directories.
    #[serde(default)]
    pub print_names: bool,
}

/// Extract an archive into a directory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Extract {
    pub archive: PathBuf,
    pub destination: PathBuf,
    /// Replace existing files.
    #[serde(default)]
    pub overwrite: bool,
    /// Leading path components to remove from each member's name.
    #[serde(default)]
    pub strip_components: usize,
}

/// Create an archive from files and directories.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Create {
    pub archive: PathBuf,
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
    pub archive: PathBuf,
}

/// Add members to an archive or remove them. Not implemented yet (backlog
/// CRT-4): starting it fails with `UnsupportedFormat`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edit {
    pub archive: PathBuf,
    #[serde(default)]
    pub add: Vec<PathBuf>,
    #[serde(default)]
    pub remove: Vec<PathBuf>,
}

/// Rewrite an archive in another format.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Convert {
    pub archive: PathBuf,
    pub output: PathBuf,
    /// The output's format; by default, the one its name implies.
    #[serde(default)]
    pub format: Option<Format>,
    #[serde(default)]
    pub level: Option<u32>,
    #[serde(default)]
    pub overwrite: bool,
}

/// Compress one stream without wrapping it in an archive.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Compress {
    pub input: PathBuf,
    pub output: PathBuf,
    /// The codec; by default, the one the output's name implies.
    #[serde(default)]
    pub format: Option<Filter>,
    #[serde(default)]
    pub level: Option<u32>,
    #[serde(default)]
    pub overwrite: bool,
}

/// Decompress one stream, detecting the codec from its contents.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decompress {
    pub input: PathBuf,
    pub output: PathBuf,
    #[serde(default)]
    pub overwrite: bool,
}

/// A member, as a listing reports it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub path: PathBuf,
    pub kind: MemberKind,
    pub size: u64,
    pub mode: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum MemberKind {
    File,
    Directory,
    Symlink { target: PathBuf },
    Hardlink { target: PathBuf },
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
        format: Format,
        seekable: bool,
        support: Box<Support>,
    },
    Listed {
        members: Vec<Member>,
    },
    Extracted {
        entries: u64,
    },
    Created {
        format: Format,
    },
    Tested {
        entries: u64,
    },
    Converted {
        format: Format,
        entries: u64,
    },
    Compressed {
        format: Filter,
    },
    Decompressed {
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
    pub writer: &'a mut dyn Write,
    /// The device and inode behind it, when it is a file, so that a job
    /// does not archive its own output.
    pub file: Option<(u64, u64)>,
}

const NO_STDOUT: &str = "this job has no standard output; give a file, or run it with job::run";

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
    mut stdout: Option<&mut Stdout<'_>>,
    progress: &Progress,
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
                extract.overwrite,
                extract.strip_components,
                progress,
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
                false,
                0,
                &Progress::default(),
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
            Ok(Outcome::Converted { format, entries })
        }
        Request::Compress(compress) => {
            let format = stream_format(compress.format, &compress.output)?;
            compress_stream(compress, format, &mut stdout, progress)?;
            Ok(Outcome::Compressed { format })
        }
        Request::Decompress(decompress) => {
            let format = decompress_stream(decompress, &mut stdout, progress)?;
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

fn extract_into(
    archive: &Path,
    destination: &Path,
    overwrite: bool,
    strip: usize,
    progress: &Progress,
) -> Result<u64> {
    fs::create_dir_all(destination)?;
    let mut extractor = Extractor::new(destination, overwrite, false, strip)?;
    progress.begin(None, Phase::Extracting);
    let mut entries = 0;
    archive::visit(archive, |entry, data| {
        progress.file(&entry.path, Some(entry.size));
        extractor.entry_with(entry, data, Restore::default())?;
        progress.file_done();
        entries += 1;
        Ok(())
    })?;
    extractor.finish()?;
    progress.finish();
    Ok(entries)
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
}

impl Engine {
    pub fn new() -> Self {
        Self::default()
    }

    /// Check `request` and start it on a new thread. An invalid request
    /// fails here, before any I/O, and starts nothing. The engine does not
    /// write to the process's standard output, so a request that would
    /// fails too; [`run`] such a request with the output it should use.
    pub fn start(&self, request: Request) -> Result<JobHandle> {
        request.validate()?;
        if request.writes_stdout() {
            return Err(Error::invalid_request(NO_STDOUT));
        }
        let id = JobId(self.next_id.fetch_add(1, Ordering::Relaxed) + 1);
        let token = CancelToken::new();
        let (sender, events) = progress::channel();
        let job_token = token.clone();
        let thread = thread::Builder::new()
            .name(format!("xc-job-{}", id.0))
            .spawn(move || {
                let progress = Progress::new(Arc::new(sender));
                let warnings = progress.clone();
                diagnostics::scope(
                    move |warning: &diagnostics::Warning| warnings.warn(warning.clone()),
                    || cancel::scope(&job_token, || run(&request, None, &progress)),
                )
            })
            .context("starting a job thread")?;
        Ok(JobHandle {
            id,
            token,
            events,
            thread,
        })
    }

    /// Start `request` and wait for it: the blocking form of
    /// [`start`](Self::start).
    pub fn run(&self, request: Request) -> Result<Outcome> {
        self.start(request)?.wait()
    }
}

/// A running job.
pub struct JobHandle {
    id: JobId,
    token: CancelToken,
    events: progress::Receiver,
    thread: thread::JoinHandle<Result<Outcome>>,
}

impl JobHandle {
    pub fn id(&self) -> JobId {
        self.id
    }

    /// The job's progress events (see `docs/events.md`). Reading them is
    /// optional; a job never waits for its reader.
    pub fn events(&self) -> &progress::Receiver {
        &self.events
    }

    /// Ask the job to stop. It stops within 250 ms and its result is an
    /// error of kind `Cancelled`.
    pub fn cancel(&self) {
        self.token.cancel();
    }

    /// Whether the job's thread has finished.
    pub fn is_finished(&self) -> bool {
        self.thread.is_finished()
    }

    /// Wait for the job to end and take its outcome.
    pub fn wait(self) -> Result<Outcome> {
        self.thread
            .join()
            .unwrap_or_else(|_| Err(Error::new(ErrorKind::Other, "the job panicked")))
    }
}
