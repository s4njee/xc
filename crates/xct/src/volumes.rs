//! Named media rotation for GNU tar's multi-volume transport.
use super::commands::{CommandLine, Running, check_status};
use super::{
    Action, Compression, Listing, Options, Warning, checkpoint, filters, hooks, listing, record,
    remote, tape,
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Cursor, Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use xc_core::codec::Filter;
use xc_core::entry::Source;
use xc_core::tarball::Style;
use xc_core::tarball::volume::{self, BLOCK, PrefixPosition, Tracking};

#[derive(Default)]
pub(super) struct Config {
    pub active: bool,
    pub length: Option<u64>,
    pub command: Option<CommandLine>,
    pub number_file: Option<PathBuf>,
    pub restrict: bool,
}

pub(super) fn read_number(config: &Config) -> Result<u64> {
    let Some(path) = &config.number_file else {
        return Ok(1);
    };
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(1),
        Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
    };
    let mut prefix = Vec::new();
    file.take(128).read_to_end(&mut prefix)?;
    let text = std::str::from_utf8(prefix.trim_ascii_start())?;
    text.split_ascii_whitespace()
        .next()
        .and_then(|number| number.parse().ok())
        .with_context(|| format!("{}: contains invalid volume number", path.display()))
}

pub(super) fn write_number(config: &Config, number: u64) -> Result<()> {
    if let Some(path) = &config.number_file {
        fs::write(path, format!("{number}\n"))
            .with_context(|| format!("writing volume number in {}", path.display()))?;
    }
    Ok(())
}

fn snapshot_name(options: &Options, action: Action) -> Option<&Path> {
    match (action, &options.incremental) {
        (Action::Create, Some(super::incremental::Mode::Listed(path))) => Some(path),
        _ => None,
    }
}

fn local_destination(path: &Path) -> Option<PathBuf> {
    let mut path = path.to_owned();
    // canonicalize cannot resolve the final target of a dangling symlink,
    // but a volume open could create that target.
    for _ in 0..40 {
        if let Ok(resolved) = fs::canonicalize(&path) {
            return Some(resolved);
        }
        match fs::read_link(&path) {
            Ok(target) => path = xc_core::parent_of(&path).join(target),
            Err(_) => return local_leaf(&path),
        }
    }
    None
}

pub(super) fn number_file_destination(config: &Config) -> Option<PathBuf> {
    config.number_file.as_deref().and_then(local_destination)
}

fn aliases(left: &Path, right: &Path) -> bool {
    left == right
        || fs::metadata(left)
            .ok()
            .zip(fs::metadata(right).ok())
            .is_some_and(|(a, b)| a.dev() == b.dev() && a.ino() == b.ino())
        || local_destination(left).is_some_and(|a| local_destination(right) == Some(a))
}

fn guard_state_files(options: &Options, action: Action, volume: &Path) -> Result<()> {
    if volume == Path::new("-") || remote::target(options, volume).is_some() {
        return Ok(());
    }
    if let Some(snapshot) = snapshot_name(options, action) {
        ensure!(
            !aliases(volume, snapshot),
            "snapshot and archive volume {} refer to the same file",
            volume.display()
        );
    }
    if let Some(number_file) = &options.volumes.number_file {
        ensure!(
            !aliases(volume, number_file),
            "volume number file and archive volume {} refer to the same file",
            volume.display()
        );
    }
    Ok(())
}

pub(super) fn validate_state_files(options: &Options, action: Action, first: &Path) -> Result<()> {
    if let Some((snapshot, number_file)) =
        snapshot_name(options, action).zip(options.volumes.number_file.as_deref())
    {
        ensure!(
            !aliases(snapshot, number_file),
            "snapshot and volume number file refer to the same file"
        );
    }
    for volume in std::iter::once(first).chain(options.archive_tail.iter().map(PathBuf::as_path)) {
        guard_state_files(options, action, volume)?;
    }
    Ok(())
}

struct Sequence<'a> {
    options: &'a Options,
    paths: Vec<PathBuf>,
    index: usize,
    looped: bool,
    global: u64,
    local: u64,
    action: Action,
    style: Style,
}

#[derive(Clone, Copy, Debug)]
struct PromptAbort {
    reason: &'static str,
    writing: bool,
}

impl std::fmt::Display for PromptAbort {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        writeln!(out, "{}", self.reason)?;
        if self.writing {
            writeln!(out, "xct: WARNING: Archive is incomplete")?;
        }
        write!(out, "xct: Error is not recoverable: exiting now")
    }
}

impl std::error::Error for PromptAbort {}

#[derive(Debug)]
struct OpenVolume(io::Error);

impl std::fmt::Display for OpenVolume {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(out)
    }
}

impl std::error::Error for OpenVolume {}

fn volume_io_error(error: anyhow::Error) -> io::Error {
    match xc_core::error::unwrapped(error).downcast::<PromptAbort>() {
        Ok(abort) => io::Error::other(abort),
        Err(error) => io::Error::other(error),
    }
}

pub(super) fn prompt_error(error: anyhow::Error) -> anyhow::Error {
    // An interrupted volume prompt is not a member-specific data error,
    // even if the reader came to the boundary in the middle of a payload.
    let abort =
        xc_core::error::causes(&error).find_map(|cause| cause.downcast_ref::<PromptAbort>());
    if let Some(&abort) = abort {
        return abort.into();
    }
    error
}

impl<'a> Sequence<'a> {
    fn new(options: &'a Options, first: &Path, action: Action) -> Result<Self> {
        let mut paths = vec![first.to_owned()];
        paths.extend_from_slice(&options.archive_tail);
        let global = read_number(&options.volumes)?;
        Ok(Self {
            options,
            paths,
            index: 0,
            looped: false,
            global,
            local: 1,
            action,
            style: options.style,
        })
    }

    fn path(&self) -> &Path {
        &self.paths[self.index]
    }

    fn finish(&self) -> Result<()> {
        write_number(&self.options.volumes, self.global)
    }

    fn open_next<T>(&mut self, mut open: impl FnMut(&Path) -> Result<T>) -> Result<T> {
        let next = self
            .global
            .checked_add(1)
            .context("Volume number overflow")?;
        self.index += 1;
        if self.index == self.paths.len() {
            self.index = 0;
            self.looped = true;
        }
        let mut prompt = self.looped;
        loop {
            if prompt {
                let chosen = if let Some(command) = &self.options.volumes.command {
                    self.finish()?;
                    self.script(command, next)?
                } else {
                    self.prompt(next)?
                };
                if let Some(path) = chosen {
                    self.paths[self.index] = path;
                }
            }
            guard_state_files(self.options, self.action, self.path())?;
            match open(self.path()) {
                Ok(volume) => {
                    self.global = next;
                    self.local += 1;
                    return Ok(volume);
                }
                Err(error) => {
                    let error = xc_core::error::unwrapped(error);
                    let open_error = error
                        .downcast_ref::<OpenVolume>()
                        .map(|local| &local.0)
                        .or_else(|| {
                            error
                                .downcast_ref::<remote::OpenFailure>()
                                .map(|remote| &remote.error)
                        });
                    let Some(inner) = open_error else {
                        return Err(error);
                    };
                    let mut err = io::stderr().lock();
                    write!(err, "xct: ")?;
                    self.options.quoting.diagnostic(&mut err, self.path())?;
                    writeln!(err, ": Warning: Cannot open: {}", listing::io_reason(inner))?;
                    prompt = true;
                }
            }
        }
    }

    fn script(&self, command: &CommandLine, next: u64) -> Result<Option<PathBuf>> {
        let mut ends = [-1, -1];
        // SAFETY: pipe2 initializes the two descriptor slots, with both ends closed on exec.
        if unsafe { libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
            return Err(io::Error::last_os_error()).context("opening volume script channel");
        }
        // SAFETY: The successful pipe call provided two owned descriptors.
        let (read, write) = unsafe { (File::from_raw_fd(ends[0]), File::from_raw_fd(ends[1])) };
        let fd = write.as_raw_fd();
        let format = if self.action != Action::Create && self.style == Style::Gnu {
            // GNU tar identifies the common GNU wire header as oldgnu when reading.
            "oldgnu"
        } else {
            hooks::format(self.style)
        };
        let mut env = hooks::base_env(self.path(), self.options.record_size, format);
        env.extend([
            ("TAR_VOLUME", next.to_string().into()),
            (
                "TAR_SUBCOMMAND",
                match self.action {
                    Action::Create => "-c",
                    Action::List => "-t",
                    Action::Compare => "-d",
                    Action::Extract => "-x",
                    Action::Append => "-r",
                    Action::Update => "-u",
                    Action::Concatenate => "-A",
                    _ => unreachable!(),
                }
                .into(),
            ),
            ("TAR_FD", fd.to_string().into()),
        ]);
        let mut script = command.shell(&env);
        // SAFETY: Only an async-signal-safe descriptor flag change follows fork.
        unsafe {
            script.pre_exec(move || {
                if libc::fcntl(fd, libc::F_SETFD, 0) == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = Running::new(script.spawn().context("starting volume script")?);
        drop(write);
        let mut name = Vec::new();
        BufReader::new(read.take(65_537)).read_until(b'\n', &mut name)?;
        check_status(child.wait()?).context("new-volume script failed")?;
        ensure!(
            name.len() <= 65_536,
            "volume script returned an overlong path"
        );
        if name.last() == Some(&b'\n') {
            name.pop();
        }
        ensure!(!name.contains(&0), "volume script returned an invalid path");
        Ok((!name.is_empty()).then(|| PathBuf::from(OsString::from_vec(name))))
    }

    fn prompt(&self, next: u64) -> Result<Option<PathBuf>> {
        let mut stderr = io::stderr().lock();
        let mut stdin = io::stdin().lock();
        let mut line = Vec::new();
        loop {
            write!(stderr, "\x07Prepare volume #{next} for ")?;
            self.options.quoting.prompt_path(&mut stderr, self.path())?;
            write!(stderr, " and hit return: ")?;
            stderr.flush()?;
            line.clear();
            if stdin.read_until(b'\n', &mut line)? == 0 {
                return Err(self.aborted("EOF where user reply was expected"));
            }
            match line[0] {
                b'\n' | b'y' | b'Y' => return Ok(None),
                b'q' => return Err(self.aborted("No new volume; exiting.\n")),
                b'n' => {
                    let name = &line[1..];
                    let start = name.iter().position(|b| !matches!(b, b' ' | b'\t'));
                    let name = start.map_or(b"".as_slice(), |start| &name[start..]);
                    let name = name.split(|&b| b == b'\n' || b == 0).next().unwrap();
                    if !name.is_empty() {
                        return Ok(Some(PathBuf::from(OsStr::from_bytes(name))));
                    }
                    writeln!(stderr, "File name not specified. Try again.")?;
                }
                b'?' => {
                    writeln!(
                        stderr,
                        " n name        Give a new file name for the next (and subsequent) volume(s)"
                    )?;
                    writeln!(stderr, " q             Abort tar")?;
                    writeln!(stderr, " y or newline  Continue operation")?;
                    if !self.options.volumes.restrict {
                        writeln!(stderr, " !             Spawn a subshell")?;
                    }
                    writeln!(stderr, " ?             Print this list")?;
                }
                b'!' if !self.options.volumes.restrict => spawn_prompt_shell(&mut stderr)?,
                _ => writeln!(stderr, "Invalid input. Type ? for help.")?,
            }
        }
    }

    fn aborted(&self, reason: &'static str) -> anyhow::Error {
        PromptAbort {
            reason,
            writing: self.action == Action::Create || is_edit(self.action),
        }
        .into()
    }
}

fn spawn_prompt_shell(err: &mut dyn Write) -> Result<()> {
    let shell = std::env::var_os("SHELL").unwrap_or_else(|| "/bin/sh".into());
    match Command::new(&shell).arg0("-sh").arg("-i").spawn() {
        // The menu resumes even if the user's interactive shell exits nonzero.
        Ok(child) => {
            if let Err(error) = Running::new(child).wait() {
                writeln!(
                    err,
                    "xct: {}: Waited for shell: {}",
                    shell.to_string_lossy(),
                    listing::io_reason(&error)
                )?;
            }
        }
        Err(error) => writeln!(
            err,
            "xct: {}: Cannot exec: {}\nxct: Error is not recoverable: exiting now",
            shell.to_string_lossy(),
            listing::io_reason(&error)
        )?,
    }
    Ok(())
}

pub(super) struct Reader<'a, 'run> {
    seq: Sequence<'a>,
    tracking: &'a Tracking,
    checkpoint: Option<&'a checkpoint::Run<'run>>,
    file: Option<VolumeInput<'a, 'run>>,
    prefix: Cursor<Vec<u8>>,
    physical: u64,
    logical: u64,
    history: Option<History>,
    empty: bool,
    detached: Option<(Style, Option<volume::Label>)>,
}

#[derive(Default)]
struct History {
    local: HashSet<Id>,
    remote: HashSet<PathBuf>,
    paths: HashSet<PathBuf>,
}

fn is_edit(action: Action) -> bool {
    matches!(
        action,
        Action::Append | Action::Update | Action::Concatenate
    )
}

impl<'a, 'run> Reader<'a, 'run> {
    pub fn open(
        options: &'a Options,
        first: &Path,
        action: Action,
        tracking: &'a Tracking,
        checkpoint: Option<&'a checkpoint::Run<'run>>,
    ) -> Result<Self> {
        let mut seq = Sequence::new(options, first, action)?;
        let edit = is_edit(action);
        let mut file = VolumeInput::open(options, first, tracking, checkpoint, false, edit)?;
        let empty = edit && file.signature.get_ref().is_empty();
        let prefix = if empty {
            super::labels::check(options, None)?;
            volume::Prefix::Replay(Vec::new(), None)
        } else {
            let position = if edit {
                PrefixPosition::EditStart
            } else {
                PrefixPosition::First
            };
            volume::prefix(&mut file, None, tracking, position, |label| {
                super::labels::check(options, label).map_err(Into::into)
            })?
        };
        let (replay, style, detached) = match prefix {
            volume::Prefix::Replay(bytes, style) => (bytes, style, None),
            volume::Prefix::Detached(style, label) => {
                (Vec::new(), Some(style), Some((style, label)))
            }
        };
        if let Some(style) = style {
            seq.style = style;
            if let Some(run) = checkpoint.filter(|_| detached.is_some()) {
                run.set_format(hooks::format(style));
            }
        }
        let physical = file.consumed;
        if detached.is_some() {
            // Logical parsing starts after the detached member, but block
            // numbers reported by an edit include its on-media bytes.
            tracking.add_hidden(physical);
        }
        let mut history = edit.then(History::default);
        if let Some(history) = &mut history {
            file.remember(first, history)?;
        }
        Ok(Self {
            seq,
            tracking,
            checkpoint,
            file: Some(file),
            prefix: Cursor::new(replay),
            physical,
            logical: 0,
            history,
            empty,
            detached,
        })
    }

    fn rotate(&mut self) -> Result<()> {
        ensure!(
            self.physical % BLOCK == 0,
            "unaligned archive volume {}",
            self.seq.path().display()
        );
        let expected = self.tracking.expected(self.logical);
        self.file
            .take()
            .context("missing archive volume")?
            .finish()?;
        let options = self.seq.options;
        let tracking = self.tracking;
        let checkpoint = self.checkpoint;
        let edit = self.history.is_some();
        let mut file = self
            .seq
            .open_next(|path| VolumeInput::open(options, path, tracking, checkpoint, true, edit))?;
        if let Some(history) = &mut self.history {
            file.remember(self.seq.path(), history)?;
        }
        let prefix = volume::prefix(
            &mut file,
            expected.as_ref(),
            self.tracking,
            PrefixPosition::Next,
            |label| super::labels::check(self.seq.options, label).map_err(Into::into),
        )
        .with_context(|| {
            format!(
                "reading volume {} ({})",
                self.seq.local,
                self.seq.path().display()
            )
        })?;
        let volume::Prefix::Replay(prefix, style) = prefix else {
            bail!("unexpected detached archive continuation while rotating media");
        };
        if let Some(style @ (Style::Pax | Style::Gnu)) = style {
            self.seq.style = style;
        }
        self.tracking
            .add_hidden(file.consumed.saturating_sub(prefix.len() as u64));
        self.prefix = Cursor::new(prefix);
        self.physical = file.consumed;
        self.file = Some(file);
        Ok(())
    }

    pub fn finish(mut self) -> Result<()> {
        self.file
            .take()
            .context("missing archive volume")?
            .finish()?;
        self.seq.finish()
    }

    pub fn finish_read(mut self) -> Result<()> {
        if let Some(file) = self.file.as_mut() {
            let media = &mut file.media.get_mut().media;
            if matches!(media, ReadMedia::Tape(_)) {
                // This is a physical positioning read, not another tar
                // record or a request to advance to a different volume.
                xc_core::copy(media, &mut io::sink())?;
            }
        }
        self.finish()
    }

    pub fn scan_edit(&mut self) -> Result<(Vec<xc_core::tarball::IndexedMember>, u64)> {
        if self.empty {
            return Ok((Vec::new(), 0));
        }
        let options = self.seq.options;
        let tracking = self.tracking;
        let checkpoint = self.checkpoint;
        xc_core::tarball::index_volumes(
            self,
            &options.metadata.pax,
            options.label.is_some(),
            tracking,
            |member| {
                if let Some(run) = checkpoint.filter(|_| !member.global) {
                    run.set_format(hooks::format(member.style));
                }
            },
        )
        .map_err(xc_core::Error::into_anyhow)
    }

    pub fn local_ids(&self) -> &HashSet<Id> {
        &self.history.as_ref().expect("edit reader").local
    }

    pub fn is_empty(&self) -> bool {
        self.empty
    }

    pub fn detached_style(&self) -> Option<Style> {
        self.detached.as_ref().map(|(style, _)| *style)
    }

    pub fn detached_pax_label(&self) -> Option<volume::Label> {
        match &self.detached {
            Some((Style::Pax, label)) => label.clone(),
            _ => None,
        }
    }

    pub fn register_scanned_media(&self, media: &InteractiveMedia<'_>) {
        if let Some(history) = &self.history {
            media.outputs.borrow_mut().extend(&history.local);
            media
                .output_paths
                .borrow_mut()
                .extend(history.paths.iter().cloned());
        }
    }

    pub fn into_writer(
        mut self,
        marker: u64,
        style: Style,
        tracking: &'a Tracking,
        listing: &'a Listing,
        protected: HashSet<Id>,
        interactive: Option<&'a InteractiveMedia<'a>>,
    ) -> Result<Writer<'a, 'run>> {
        let offset = if self.empty {
            0
        } else {
            self.physical
                .checked_sub(BLOCK)
                .context("missing end block on archive volume")?
        };
        let history = self.history.take().context("not an edit reader")?;
        let file = self.file.take().context("missing archive volume")?;
        let record_size = self.seq.options.record_size;
        let (media, prefix) = file.edit_at(offset, record_size)?;
        if let Some(session) = interactive {
            session.remember(self.seq.path(), &media)?;
        }
        self.seq.style = style;
        if self.seq.local > 1 {
            tracking.enter_next_volume();
        }
        // GNU limits the bytes written by this invocation, not the bytes
        // already on this medium before the rewritten record.
        let output = OutputState::new(&self.seq, protected, history.local);
        let mut writer = Writer::start(
            self.seq,
            media,
            tracking,
            listing,
            self.checkpoint,
            InitialWrite {
                output,
                seen_remote: Some(history.remote),
                prefix,
                marker,
            },
        )?;
        writer.interactive = interactive;
        Ok(writer)
    }
}

enum ReadMedia {
    Local(File),
    Tape(tape::Reader<File>),
    Remote(Box<remote::Remote>),
}

impl Read for ReadMedia {
    fn read(&mut self, dest: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Local(file) => file.read(dest),
            Self::Tape(file) => match file.read(dest) {
                Err(error) if error.raw_os_error() == Some(libc::ENOSPC) => Ok(0),
                result => result,
            },
            Self::Remote(archive) => match archive.read(dest) {
                Err(error) if archive.end_of_media_on_read(&error) => Ok(0),
                result => result,
            },
        }
    }
}

struct VolumeInput<'a, 'run> {
    media: BufReader<ReadRecords<'a, 'run>>,
    signature: Cursor<Vec<u8>>,
    consumed: u64,
}

impl<'a, 'run> VolumeInput<'a, 'run> {
    fn open(
        options: &Options,
        path: &Path,
        tracking: &'a Tracking,
        checkpoint: Option<&'a checkpoint::Run<'run>>,
        first_after_switch: bool,
        edit: bool,
    ) -> Result<Self> {
        ensure!(
            path != Path::new("-"),
            "multi-volume archives require named local or remote media"
        );
        let media = if remote::target(options, path).is_some() {
            ReadMedia::Remote(Box::new(remote::Remote::open(
                options,
                path,
                match (edit, first_after_switch) {
                    (true, false) => remote::Access::ReadWrite,
                    (true, true) => remote::Access::ReadWriteExisting,
                    (false, _) => remote::Access::Read,
                },
            )?))
        } else {
            let file = OpenOptions::new()
                .read(true)
                .write(edit)
                .create(edit && !first_after_switch)
                .truncate(false)
                .custom_flags(libc::O_NONBLOCK)
                .open(path)
                .map_err(OpenVolume)
                .with_context(|| format!("opening archive volume {}", path.display()))?;
            if file.metadata()?.is_file() {
                ReadMedia::Local(file)
            } else if tape::is_device(&file) {
                ReadMedia::Tape(tape::Reader::new(file, options.record_size)?)
            } else {
                bail!("multi-volume input requires named regular files or tape devices");
            }
        };
        // Keep the physical record containing the first end marker available
        // when an in-place tape edit switches from reading to writing.
        let read_full_records =
            options.read_full_records && !(edit && matches!(&media, ReadMedia::Tape(_)));
        let warn_size = !first_after_switch
            && matches!(&media, ReadMedia::Tape(_))
            && options.warnings.enabled(Warning::RecordSize);
        let mut media = BufReader::with_capacity(
            options.record_size,
            ReadRecords {
                media,
                path: path.to_owned(),
                record_size: options.record_size,
                read_full_records,
                tracking,
                checkpoint,
                first_after_switch,
                warn_size,
            },
        );
        let mut signature = Vec::new();
        (&mut media).take(8).read_to_end(&mut signature)?;
        ensure!(
            Filter::detect(&signature) == Filter::None,
            "Cannot use multi-volume compressed archives"
        );
        Ok(Self {
            media,
            signature: Cursor::new(signature),
            consumed: 0,
        })
    }

    fn finish(self) -> Result<()> {
        match self.media.into_inner().media {
            ReadMedia::Local(_) => Ok(()),
            ReadMedia::Tape(file) => Ok(tape::close(file.into_inner())?),
            ReadMedia::Remote(archive) => archive.finish(),
        }
    }

    fn remember(&self, path: &Path, history: &mut History) -> Result<()> {
        let fresh = match &self.media.get_ref().media {
            ReadMedia::Local(file) => {
                let meta = file.metadata()?;
                if let Some(leaf) = local_leaf(path) {
                    history.paths.insert(leaf);
                }
                history.local.insert((meta.dev(), meta.ino()))
            }
            ReadMedia::Remote(_) => history.remote.insert(path.to_owned()),
            ReadMedia::Tape(_) => true,
        };
        ensure!(
            fresh,
            "archive volume {} repeats an earlier volume",
            path.display()
        );
        Ok(())
    }

    fn edit_at(self, offset: u64, record_size: usize) -> Result<(WriteMedia, Vec<u8>)> {
        let head = (offset % record_size as u64) as usize;
        let origin = offset - head as u64;
        let mut prefix = vec![0; head];
        let mut seek = |file: &mut dyn EditMedia| -> Result<()> {
            let pos = SeekFrom::Start(origin);
            ensure!(
                file.seek(pos)? == origin,
                "could not locate the archive rewrite record"
            );
            file.read_exact(&mut prefix)?;
            ensure!(
                file.seek(pos)? == origin,
                "could not return to the archive rewrite record"
            );
            Ok(())
        };
        let media = match self.media.into_inner().media {
            ReadMedia::Local(mut file) => {
                seek(&mut file)?;
                WriteMedia::Local(file)
            }
            ReadMedia::Remote(mut file) => {
                seek(file.as_mut()).context("positioning the final remote archive volume")?;
                WriteMedia::Remote(file)
            }
            ReadMedia::Tape(file) => {
                let (file, prefix) = file.rewrite_record(offset, record_size)?;
                return Ok((WriteMedia::Tape(file), prefix));
            }
        };
        Ok((media, prefix))
    }
}

trait EditMedia: Read + Seek {}
impl<T: Read + Seek> EditMedia for T {}

impl Read for VolumeInput<'_, '_> {
    fn read(&mut self, dest: &mut [u8]) -> io::Result<usize> {
        let n = self.signature.read(dest)?;
        let n = if n == 0 { self.media.read(dest)? } else { n };
        self.consumed += n as u64;
        Ok(n)
    }
}

// Volume prefixes are read through this layer, not synthetic bytes injected
// into the logical stream. Before rotating, GNU fires a checkpoint for the
// old volume's EOF. It immediately reads the first record on the next volume
// within that same request, and does not add that full record to read totals.
struct ReadRecords<'a, 'run> {
    media: ReadMedia,
    path: PathBuf,
    record_size: usize,
    read_full_records: bool,
    tracking: &'a Tracking,
    checkpoint: Option<&'a checkpoint::Run<'run>>,
    first_after_switch: bool,
    warn_size: bool,
}

impl Read for ReadRecords<'_, '_> {
    fn read(&mut self, dest: &mut [u8]) -> io::Result<usize> {
        if self.tracking.draining() {
            return self.media.read(dest);
        }
        let size = dest.len().min(self.record_size);
        if size == 0 {
            return Ok(0);
        }
        let first = std::mem::take(&mut self.first_after_switch);
        if !first {
            if let Some(run) = self.checkpoint {
                run.before_record_at(false, &self.path)?;
            }
        }
        let record = record::read_physical(&mut dest[..size], self.read_full_records, |buf| {
            self.media.read(buf)
        })?;
        if std::mem::take(&mut self.warn_size) {
            record::report_read_size(record.first, self.record_size);
        }
        let count = record.blocks * BLOCK as usize;
        if (!first || record.first != self.record_size) && count == self.record_size {
            if let Some(run) = self.checkpoint {
                run.committed(false, count as u64);
            }
        }
        Ok(count)
    }
}

impl Read for Reader<'_, '_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        loop {
            xc_core::check_interrupt()?;
            let prefix = self.prefix.read(buf)?;
            if prefix != 0 {
                self.logical += prefix as u64;
                return Ok(prefix);
            }
            let n = self
                .file
                .as_mut()
                .ok_or_else(|| io::Error::other("missing archive volume"))?
                .read(buf)?;
            if n != 0 {
                self.physical += n as u64;
                self.logical += n as u64;
                return Ok(n);
            }
            if self.tracking.draining() || self.detached.is_some() {
                // This medium must contain the end block to edit. The next
                // named volume may be an empty destination for the writer.
                return Ok(0);
            }
            self.rotate().map_err(volume_io_error)?;
        }
    }
}

impl xc_core::tarball::input::Input for Reader<'_, '_> {
    fn drain_after_read(&self) -> bool {
        false
    }
}

type Id = (u64, u64);

// Ordinary -w creation discovers sources as the user answers. Keep the
// archive identities visible to that walk, and inspect an existing output
// before truncating it even if its matching input has not been prompted yet.
pub(super) struct InteractiveMedia<'a> {
    protects_input: &'a dyn Fn(Id) -> Result<bool>,
    outputs: RefCell<HashSet<Id>>,
    output_paths: RefCell<HashSet<PathBuf>>,
}

impl<'a> InteractiveMedia<'a> {
    pub fn new(protects_input: &'a dyn Fn(Id) -> Result<bool>) -> Self {
        Self {
            protects_input,
            outputs: RefCell::default(),
            output_paths: RefCell::default(),
        }
    }

    pub fn is_output(&self, source: &Source) -> bool {
        self.has_output(&source.disk, &source.metadata)
    }

    pub fn is_output_path(&self, path: &Path, follow_symlinks: bool) -> bool {
        let meta = if follow_symlinks {
            fs::metadata(path)
        } else {
            fs::symlink_metadata(path)
        };
        meta.is_ok_and(|meta| self.has_output(path, &meta))
    }

    fn has_output(&self, path: &Path, meta: &fs::Metadata) -> bool {
        self.outputs.borrow().contains(&(meta.dev(), meta.ino()))
            || meta.file_type().is_symlink()
                && local_leaf(path).is_some_and(|path| self.output_paths.borrow().contains(&path))
    }

    fn remember(&self, path: &Path, media: &WriteMedia) -> Result<()> {
        if let WriteMedia::Local(file) = media {
            let meta = file.metadata()?;
            self.outputs.borrow_mut().insert((meta.dev(), meta.ino()));
            if let Some(path) = local_leaf(path) {
                self.output_paths.borrow_mut().insert(path);
            }
        }
        Ok(())
    }
}

fn local_leaf(path: &Path) -> Option<PathBuf> {
    let name = path.file_name()?;
    fs::canonicalize(xc_core::parent_of(path))
        .ok()
        .map(|parent| parent.join(name))
}

pub(super) struct Writer<'a, 'run> {
    seq: Sequence<'a>,
    tracking: &'a Tracking,
    listing: &'a Listing,
    checkpoint: Option<&'a checkpoint::Run<'run>>,
    file: Option<WriteMedia>,
    // Only acknowledged bytes advance the medium or the logical archive.
    // For an encoded first medium these are the bytes fed to the codec.
    physical: u64,
    committed: u64,
    volume_start: u64,
    // Continuation headers are physical bytes, not part of the logical tar.
    prefix: Vec<u8>,
    pending: Vec<u8>,
    spans: VecDeque<PendingSpan>,
    record: Vec<u8>,
    limit: u64,
    output: OutputState,
    seen_remote: Option<HashSet<PathBuf>>,
    marker: u64,
    interactive: Option<&'a InteractiveMedia<'a>>,
    failed: bool,
}

#[derive(Default)]
struct InitialWrite {
    output: OutputState,
    seen_remote: Option<HashSet<PathBuf>>,
    prefix: Vec<u8>,
    marker: u64,
}

#[derive(Default)]
struct OutputState {
    protected: HashSet<Id>,
    seen: HashSet<Id>,
    named: HashSet<PathBuf>,
    preserved: HashSet<PathBuf>,
}

impl OutputState {
    fn new(seq: &Sequence<'_>, protected: HashSet<Id>, seen: HashSet<Id>) -> Self {
        let named = if seq.options.backup.is_some() {
            seq.paths
                .iter()
                .filter(|path| remote::target(seq.options, path).is_none())
                .flat_map(|path| {
                    [local_leaf(path), local_destination(path)]
                        .into_iter()
                        .flatten()
                })
                .collect()
        } else {
            HashSet::new()
        };
        Self {
            protected,
            seen,
            named,
            preserved: HashSet::new(),
        }
    }
}

struct PendingSpan {
    end: u64,
    state: volume::WriteState,
}

impl<'a, 'run> Writer<'a, 'run> {
    pub fn open(
        options: &'a Options,
        first: &Path,
        sources: &[Source],
        tracking: &'a Tracking,
        listing: &'a Listing,
        checkpoint: Option<&'a checkpoint::Run<'run>>,
        interactive: Option<&'a InteractiveMedia<'a>>,
    ) -> Result<Self> {
        let seq = Sequence::new(options, first, Action::Create)?;
        let limit = Self::limit(options)?;
        if let Some(label) = super::labels::for_volume(options, 1) {
            let prefix =
                volume::encode(None, options.style, 1, Some(&label), &options.metadata.pax)?;
            ensure!(
                (prefix.len() as u64) < limit,
                "tape length too small for the volume label"
            );
        }
        let protected = sources
            .iter()
            .map(|src| (src.metadata.dev(), src.metadata.ino()))
            .chain(listing.identity())
            .collect();
        let mut output = OutputState::new(&seq, protected, HashSet::new());
        let initial_guard = interactive.filter(|_| options.backup.is_some());
        let file = WriteMedia::open(
            options,
            first,
            &mut output,
            initial_guard,
            listing,
            Action::Create,
        )?;
        if let Some(session) = interactive {
            session.remember(first, &file)?;
        }
        // GNU resolves -a after rejecting explicit compressors with -M.
        // Its encoder sees the first medium's tar records only. -L and
        // checkpoint totals count those records before compression.
        let filter = options.create_filter(first);
        let file = file.with_compression(&filter, options.record_size)?;
        let mut writer = Self::start(
            seq,
            file,
            tracking,
            listing,
            checkpoint,
            InitialWrite {
                output,
                ..InitialWrite::default()
            },
        )?;
        writer.interactive = interactive;
        Ok(writer)
    }

    fn limit(options: &Options) -> Result<u64> {
        let record = options.record_size as u64;
        options
            .volumes
            .length
            .map(|length| {
                length
                    .div_ceil(record)
                    .checked_mul(record)
                    .context("tape length overflows archive record size")
            })
            .transpose()
            .map(|limit| limit.unwrap_or(u64::MAX))
    }

    fn start(
        seq: Sequence<'a>,
        file: WriteMedia,
        tracking: &'a Tracking,
        listing: &'a Listing,
        checkpoint: Option<&'a checkpoint::Run<'run>>,
        initial: InitialWrite,
    ) -> Result<Self> {
        let limit = Self::limit(seq.options)?;
        let mut record_buffer = Vec::new();
        record_buffer
            .try_reserve_exact(seq.options.record_size)
            .context("allocating an archive record")?;
        Ok(Self {
            seq,
            tracking,
            listing,
            checkpoint,
            file: Some(file),
            physical: 0,
            committed: 0,
            volume_start: 0,
            prefix: initial.prefix,
            pending: Vec::new(),
            spans: VecDeque::new(),
            record: record_buffer,
            limit,
            output: initial.output,
            seen_remote: initial.seen_remote,
            marker: initial.marker,
            interactive: None,
            failed: false,
        })
    }

    fn rotate_at_limit(&mut self) -> Result<()> {
        // The fixed limit is detected during a record request on the
        // current volume. The same data will then be requested again on
        // the next medium, with any continuation headers prepended.
        if let Some(run) = self.checkpoint {
            run.before_record_at(true, self.seq.path())?;
        }
        self.tracking
            .add_write_gap(self.seq.options.record_size as u64);
        self.rotate(true)
    }

    fn continuation(&self, full_record_rejected: bool) -> Option<volume::Continuation> {
        self.spans
            .front()
            .map_or_else(
                || {
                    self.tracking.write_state().expected_at(
                        self.committed,
                        self.seq.style,
                        full_record_rejected,
                    )
                },
                |span| {
                    span.state
                        .expected_at(self.committed, self.seq.style, full_record_rejected)
                },
            )
            .or_else(|| {
                if full_record_rejected {
                    self.spans
                        .iter()
                        .take_while(|span| !span.state.is_sparse())
                        .find_map(|span| span.state.upcoming_member(self.committed))
                } else {
                    None
                }
            })
    }

    fn next_prefix(
        &self,
        expected: Option<&volume::Continuation>,
    ) -> Result<(Vec<u8>, Option<volume::Label>)> {
        let local = self.seq.local + 1;
        let label = super::labels::for_volume(self.seq.options, local);
        let prefix = volume::encode(
            expected,
            self.seq.style,
            local,
            label.as_ref(),
            &self.seq.options.metadata.pax,
        )?;
        Ok((prefix, label))
    }

    fn rotate(&mut self, full_record_rejected: bool) -> Result<()> {
        let expected = self.continuation(full_record_rejected);
        let (prefix, label) = self.next_prefix(expected.as_ref())?;
        self.rotate_to(expected.as_ref(), prefix, label)
    }

    fn rotate_to(
        &mut self,
        expected: Option<&volume::Continuation>,
        prefix: Vec<u8>,
        label: Option<volume::Label>,
    ) -> Result<()> {
        if self.seq.style == Style::Gnu {
            if let Some(part) = expected {
                if part.name.as_os_str().as_bytes().len() > 100 {
                    let mut err = io::stderr().lock();
                    write!(err, "xct: ")?;
                    self.seq.options.quoting.diagnostic(&mut err, &part.name)?;
                    writeln!(
                        err,
                        ": file name too long to be stored in a GNU multivolume header, truncated"
                    )?;
                }
            }
        }
        ensure!(
            (prefix.len() as u64) < self.limit,
            "tape length too small for continuation header"
        );
        self.file
            .take()
            .context("missing archive volume")?
            .finish()?;
        let options = self.seq.options;
        let action = self.seq.action;
        let file = self.seq.open_next(|path| {
            if let Some(paths) = &self.seen_remote {
                ensure!(
                    !paths.contains(path),
                    "archive volume {} would overwrite an earlier volume",
                    path.display()
                );
            }
            let media = WriteMedia::open(
                options,
                path,
                &mut self.output,
                self.interactive,
                self.listing,
                action,
            )?;
            if let Some(session) = self.interactive {
                session.remember(path, &media)?;
            }
            if let (WriteMedia::Remote(_), Some(paths)) = (&media, &mut self.seen_remote) {
                paths.insert(path.to_owned());
            }
            Ok(media)
        })?;
        self.tracking.enter_next_volume();
        if self.seq.style == Style::Gnu && self.seq.options.verbose > 0 {
            if let Some(label) = &label {
                super::labels::print(
                    self.listing,
                    label,
                    self.seq.options,
                    0,
                    &xc_core::tarball::Pax::default(),
                    self.committed
                        .saturating_add(self.marker)
                        .saturating_add(self.tracking.write_overhead())
                        / BLOCK,
                )?;
            }
        }
        self.tracking.add_hidden(prefix.len() as u64);
        self.physical = 0;
        self.volume_start = self.committed;
        self.prefix = prefix;
        self.file = Some(file);
        Ok(())
    }

    fn keep_inline_sparse_map_together(&mut self) -> Result<()> {
        if self.physical == 0 || !self.prefix.is_empty() || self.limit == u64::MAX {
            return Ok(());
        }
        // GNU tar counts a volume prefix encountered while decoding a PAX
        // 1.0 sparse map as sparse data. Change media early if the pending
        // record contains that member's header and the complete map will
        // fit on the next medium. No data from the record has been written.
        let available = self.limit - self.physical;
        let Some(needs) = self
            .spans
            .iter()
            .filter_map(|span| span.state.inline_sparse_map())
            .filter(|map| map.map_start > self.committed)
            .map(|map| map.data_start - self.committed)
            .find(|&needed| needed > available && needed <= self.limit)
        else {
            return Ok(());
        };
        let expected = self.continuation(false);
        let (prefix, label) = self.next_prefix(expected.as_ref())?;
        if needs <= self.limit.saturating_sub(prefix.len() as u64) {
            self.rotate_to(expected.as_ref(), prefix, label)?;
        }
        Ok(())
    }

    fn flush_records(&mut self, finishing: bool) -> Result<()> {
        let record_size = self.seq.options.record_size;
        while !self.prefix.is_empty() || !self.pending.is_empty() {
            if !finishing && self.prefix.len() + self.pending.len() < record_size {
                break;
            }
            if self.physical == self.limit {
                debug_assert!(self.prefix.is_empty());
                self.rotate_at_limit()?;
            } else {
                self.keep_inline_sparse_map_together()?;
            }
            let structural = self.prefix.len().min(record_size);
            let data = self.pending.len().min(record_size - structural);
            self.record.clear();
            self.record.extend_from_slice(&self.prefix[..structural]);
            self.record.extend_from_slice(&self.pending[..data]);
            self.record.resize(record_size, 0);
            xc_core::check_interrupt()?;
            if let Some(run) = self.checkpoint {
                run.before_record_at(true, self.seq.path())?;
            }
            let written = self
                .file
                .as_mut()
                .context("missing archive volume")?
                .write_record(&self.record)
                .with_context(|| format!("writing archive volume {}", self.seq.path().display()))?;
            if let Some(run) = self.checkpoint {
                run.committed(true, written as u64);
            }
            ensure!(
                written % BLOCK as usize == 0,
                "write did not end on a block boundary"
            );
            let written_prefix = written.min(structural);
            let written_data = (written - written_prefix).min(data);
            self.prefix.drain(..written_prefix);
            self.pending.drain(..written_data);
            self.physical += written as u64;
            self.committed += written_data as u64;
            while self
                .spans
                .front()
                .is_some_and(|span| span.end <= self.committed)
            {
                self.spans.pop_front();
            }
            if written < record_size && (!self.prefix.is_empty() || !self.pending.is_empty()) {
                ensure!(
                    self.prefix.is_empty(),
                    "end of media within a volume continuation header"
                );
                ensure!(
                    self.committed > self.volume_start,
                    "end of media before writing any archive blocks to this volume"
                );
                self.tracking.add_write_gap((record_size - written) as u64);
                self.rotate(written == 0)?;
            }
        }
        Ok(())
    }

    pub fn finish(mut self) -> Result<()> {
        self.flush_records(true)?;
        self.file
            .take()
            .context("missing archive volume")?
            .finish()?;
        self.seq.finish()
    }
}

enum WriteMedia {
    Local(File),
    Tape(File),
    Remote(Box<remote::Remote>),
    Compressed(Box<filters::Encoder<CompressedDestination>>),
}

impl WriteMedia {
    fn with_compression(self, filter: &Compression, record_size: usize) -> Result<Self> {
        if filter.is_none() {
            return Ok(self);
        }
        let destination = match self {
            Self::Local(file) => CompressedDestination::Local(file),
            Self::Tape(file) => {
                CompressedDestination::Tape(tape::Writer::new(file, record_size, false)?)
            }
            Self::Remote(remote) => CompressedDestination::Remote(remote::Records::new(remote)),
            Self::Compressed(_) => unreachable!("only the first medium is compressed"),
        };
        Ok(Self::Compressed(Box::new(filter.encoder(destination)?)))
    }

    fn open(
        options: &Options,
        path: &Path,
        output: &mut OutputState,
        interactive: Option<&InteractiveMedia<'_>>,
        listing: &Listing,
        action: Action,
    ) -> Result<Self> {
        ensure!(
            path != Path::new("-"),
            "multi-volume archives require named local or remote media"
        );
        if remote::target(options, path).is_some() {
            let archive = remote::Remote::open(options, path, remote::Access::Create)?;
            return Ok(Self::Remote(Box::new(archive)));
        }
        if let Some(policy) = &options.backup {
            open_with_backup(path, policy, output, interactive, options, action, listing)
        } else {
            open_write(path, &output.protected, &mut output.seen, interactive)
        }
    }

    fn finish(self) -> Result<()> {
        match self {
            Self::Local(mut file) => Ok(file.flush()?),
            Self::Tape(file) => Ok(tape::close(file)?),
            Self::Remote(archive) => archive.finish(),
            Self::Compressed(encoder) => {
                let (destination, padding) = (*encoder).finish()?;
                destination.finish(padding)
            }
        }
    }

    fn write_record(&mut self, record: &[u8]) -> io::Result<usize> {
        match self {
            Self::Local(file) | Self::Tape(file) => loop {
                match file.write(record) {
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                        xc_core::check_interrupt()?;
                    }
                    Err(error)
                        if matches!(
                            error.raw_os_error(),
                            Some(libc::ENOSPC | libc::EIO | libc::ENXIO)
                        ) =>
                    {
                        return Ok(0);
                    }
                    result => return result,
                }
            },
            Self::Remote(archive) => archive.write_volume_record(record),
            Self::Compressed(encoder) => {
                encoder.write_all(record)?;
                Ok(record.len())
            }
        }
    }
}

enum CompressedDestination {
    Local(File),
    Tape(tape::Writer),
    Remote(remote::Records<Box<remote::Remote>>),
}

impl CompressedDestination {
    fn finish(self, padding: record::Padding) -> Result<()> {
        match self {
            Self::Local(mut file) => Ok(file.flush()?),
            Self::Tape(records) => Ok(tape::close(records.finish(padding)?.file)?),
            Self::Remote(records) => records.finish(padding)?.finish(),
        }
    }

    fn writer(&mut self) -> &mut dyn Write {
        match self {
            Self::Local(file) => file,
            Self::Tape(records) => records,
            Self::Remote(records) => records,
        }
    }
}

impl Write for CompressedDestination {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.writer().write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.writer().flush()
    }
}

fn open_write(
    path: &Path,
    protected: &HashSet<Id>,
    seen: &mut HashSet<Id>,
    interactive: Option<&InteractiveMedia<'_>>,
) -> Result<WriteMedia> {
    // Check the opened descriptor before truncating. This also protects a
    // source/earlier volume supplied under a hardlink name by a helper.
    let open = |exclusive| {
        OpenOptions::new()
            .write(true)
            .create(true)
            .create_new(exclusive)
            .truncate(false)
            .custom_flags(libc::O_NONBLOCK)
            .open(path)
    };
    let (file, created) = if interactive.is_some() {
        match open(true) {
            Ok(file) => Ok((file, true)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                open(false).map(|file| (file, false))
            }
            Err(error) => Err(error),
        }
    } else {
        open(false).map(|file| (file, false))
    }
    .map_err(OpenVolume)
    .with_context(|| format!("opening archive volume {}", path.display()))?;
    let meta = file.metadata()?;
    let id = (meta.dev(), meta.ino());
    ensure!(
        !protected.contains(&id),
        "archive volume {} is also a backup input",
        path.display()
    );
    if !meta.is_file() && tape::is_device(&file) {
        // The operator may reuse this drive after changing its medium.
        return Ok(WriteMedia::Tape(file));
    }
    ensure!(
        meta.is_file(),
        "multi-volume output requires named regular files or tape devices"
    );
    ensure!(
        seen.insert(id),
        "archive volume {} would overwrite an earlier volume",
        path.display()
    );
    if let Some(session) = interactive.filter(|_| !created) {
        ensure!(
            !(session.protects_input)(id)?,
            "archive volume {} is also a backup input",
            path.display()
        );
    }
    file.set_len(0)?;
    Ok(WriteMedia::Local(file))
}

fn open_with_backup(
    path: &Path,
    policy: &xc_core::entry::backup::Policy,
    output: &mut OutputState,
    interactive: Option<&InteractiveMedia<'_>>,
    options: &Options,
    action: Action,
    listing: &Listing,
) -> Result<WriteMedia> {
    use cap_std::fs::{Dir, MetadataExt as _, OpenOptions as DirOptions};

    let parent = xc_core::parent_of(path);
    let dir = Dir::open_ambient_dir(parent, cap_std::ambient_authority()).map_err(OpenVolume)?;
    let leaf = Path::new(
        path.file_name()
            .context("archive volume must have a file name")?,
    );
    let location = local_leaf(path).context("resolving archive volume's parent")?;
    ensure!(
        !output.preserved.contains(&location),
        "archive volume {} would overwrite an earlier volume or its backup",
        path.display()
    );
    let metadata = symlink_metadata(&dir, leaf).map_err(OpenVolume)?;
    let followed = metadata
        .as_ref()
        .filter(|m| m.is_symlink())
        .and_then(|_| fs::metadata(path).ok());
    // Keep the no-backup path for devices, including a symlink to a tape
    // drive. A directory or unsupported special file is never renamed.
    if metadata
        .as_ref()
        .is_some_and(|m| !m.is_file() && !m.is_symlink())
        || followed.as_ref().is_some_and(|m| !m.is_file())
    {
        return open_write(path, &output.protected, &mut output.seen, interactive);
    }
    let identities = metadata
        .iter()
        .map(|m| (m.dev(), m.ino()))
        .chain(followed.iter().map(|m| (m.dev(), m.ino())));
    for id in identities.clone() {
        check_volume_identity(output, interactive, path, id)?;
    }
    let sibling = |leaf: &Path| path.parent().unwrap_or_else(|| Path::new("")).join(leaf);
    let saved = if let Some(original) = &metadata {
        policy
            .make_checked(&dir, leaf, true, |name, replaces| {
                let backup = sibling(name);
                let location = local_leaf(&backup).context("resolving backup destination")?;
                if output.named.contains(&location) || output.preserved.contains(&location) {
                    return Err(anyhow!(
                        "backup {} would overwrite another archive volume or its backup",
                        backup.display()
                    )
                    .into());
                }
                guard_state_files(options, action, &backup)?;
                if replaces {
                    if let Some(meta) = symlink_metadata(&dir, name)? {
                        check_volume_identity(
                            output,
                            interactive,
                            &backup,
                            (meta.dev(), meta.ino()),
                        )?;
                    }
                }
                let current = dir.symlink_metadata(leaf)?;
                if (current.dev(), current.ino()) != (original.dev(), original.ino()) {
                    return Err(anyhow!(
                        "archive volume {} changed before it could be backed up",
                        path.display()
                    )
                    .into());
                }
                Ok(())
            })
            .map_err(|error| match error.into_anyhow().downcast::<io::Error>() {
                Ok(error) => OpenVolume(error).into(),
                Err(error) => error,
            })?
    } else {
        None
    };
    let (replacement, saved) = open_or_restore(saved, || {
        dir.open_with(leaf, DirOptions::new().write(true).create_new(true))
            .map(cap_std::fs::File::into_std)
    })?;
    let meta = replacement.metadata()?;
    output.seen.extend(identities);
    output.seen.insert((meta.dev(), meta.ino()));
    output.preserved.insert(location);
    if let Some(saved) = saved {
        let backup = sibling(&saved.backup_path);
        if let Some(location) = local_leaf(&backup) {
            output.preserved.insert(location);
        }
        if options.verbose > 0 {
            let mut report = listing;
            write!(report, "Renaming ")?;
            options.quoting.prompt_path(&mut report, path)?;
            write!(report, " to ")?;
            options.quoting.prompt_path(&mut report, &backup)?;
            writeln!(report)?;
        }
    }
    Ok(WriteMedia::Local(replacement))
}

fn symlink_metadata(
    dir: &cap_std::fs::Dir,
    path: &Path,
) -> io::Result<Option<cap_std::fs::Metadata>> {
    match dir.symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn check_volume_identity(
    output: &OutputState,
    interactive: Option<&InteractiveMedia<'_>>,
    path: &Path,
    id: Id,
) -> Result<()> {
    ensure!(
        !output.seen.contains(&id),
        "archive volume {} would overwrite an earlier volume or its backup",
        path.display()
    );
    ensure!(
        !output.protected.contains(&id),
        "archive volume {} is also a backup input or report file",
        path.display()
    );
    if let Some(session) = interactive {
        ensure!(
            !(session.protects_input)(id)?,
            "archive volume {} is also a backup input",
            path.display()
        );
    }
    Ok(())
}

fn open_or_restore(
    saved: Option<xc_core::entry::backup::Saved>,
    open: impl FnOnce() -> io::Result<File>,
) -> Result<(File, Option<xc_core::entry::backup::Saved>)> {
    match open() {
        Ok(file) => Ok((file, saved)),
        Err(error) => {
            if let Some(saved) = saved {
                saved.restore().with_context(|| error.to_string())?;
            }
            Err(OpenVolume(error).into())
        }
    }
}

impl Write for Writer<'_, '_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.failed {
            // The tar builder attempts to finish on drop, even after a write
            // failed. Do not prompt or open more media during that cleanup.
            return Err(io::Error::other("archive volume write already failed"));
        }
        let result = (|| {
            xc_core::check_interrupt()?;
            // A record remains pending until the archiver requests the
            // next block. GNU captures the next member's block number
            // before that request, so a rollover must not happen early.
            self.flush_records(false).map_err(volume_io_error)?;
            let available = self.seq.options.record_size - self.prefix.len() - self.pending.len();
            let n = available.min(buf.len());
            self.pending.extend_from_slice(&buf[..n]);
            self.spans.push_back(PendingSpan {
                end: self.committed + self.pending.len() as u64,
                state: self.tracking.write_state(),
            });
            Ok(n)
        })();
        self.failed = result.is_err();
        result
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.failed {
            return Err(io::Error::other("archive volume write already failed"));
        }
        let result = self.flush_records(false).map_err(volume_io_error);
        self.failed = result.is_err();
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cap_std::fs::Dir;

    #[test]
    fn failed_replacement_restores_a_volume_without_overwriting_a_new_file() {
        let temp = tempfile::tempdir().unwrap();
        let dir = Dir::open_ambient_dir(temp.path(), cap_std::ambient_authority()).unwrap();
        let policy = xc_core::entry::backup::Policy::parse(Some(OsStr::new("numbered")), None)
            .unwrap()
            .unwrap();
        let leaf = Path::new("volume");
        dir.write(leaf, b"previous data").unwrap();
        let saved = policy.make(&dir, leaf, true).unwrap();
        assert!(!dir.exists(leaf));
        let failure = open_or_restore(saved, || Err(io::ErrorKind::PermissionDenied.into()));
        assert!(matches!(failure, Err(error) if error.is::<OpenVolume>()));
        assert_eq!(dir.read(leaf).unwrap(), b"previous data");
        assert!(!dir.exists("volume.~1~"));

        let saved = policy.make(&dir, leaf, true).unwrap();
        let failure = open_or_restore(saved, || {
            dir.write(leaf, b"new file")?;
            Err(io::ErrorKind::AlreadyExists.into())
        });
        assert!(matches!(failure, Err(error) if format!("{error:#}").contains("restoring backup")));
        assert_eq!(dir.read(leaf).unwrap(), b"new file");
        assert_eq!(dir.read("volume.~1~").unwrap(), b"previous data");
    }
}
