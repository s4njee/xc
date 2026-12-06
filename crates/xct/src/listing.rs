//! The distinct channel for member listings and other archive reports.
use super::{Action, Options, fatal};
use anyhow::{Result, ensure};
use std::cell::Cell;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub(super) struct Listing {
    channel: Channel,
    columns: Cell<(usize, usize)>,
}

enum Channel {
    Stdout,
    Stderr,
    Index { file: File, paths: Vec<PathBuf> },
}

fn absolute_leaf(path: &Path) -> io::Result<PathBuf> {
    let leaf = path.file_name().ok_or_else(|| {
        io::Error::from_raw_os_error(if path.as_os_str().is_empty() {
            libc::ENOENT
        } else {
            libc::EISDIR
        })
    })?;
    Ok(fs::canonicalize(xc_core::parent_of(path))?.join(leaf))
}

fn inode(metadata: &Metadata) -> (u64, u64) {
    (metadata.dev(), metadata.ino())
}

pub(super) fn io_reason(error: &io::Error) -> String {
    let message = error.to_string();
    let suffix = error.raw_os_error().map(|n| format!(" (os error {n})"));
    suffix
        .as_deref()
        .and_then(|suffix| message.strip_suffix(suffix))
        .map(str::to_owned)
        .unwrap_or(message)
}

pub(super) fn open_error(path: &Path, error: io::Error) -> anyhow::Error {
    fatal(format!(
        "{}: Cannot open: {}",
        path.display(),
        io_reason(&error)
    ))
}

impl Listing {
    fn new(channel: Channel) -> Self {
        Self {
            channel,
            columns: Cell::new((19, 16)),
        }
    }

    /// The combined owner/size column and the date column only grow. Each
    /// printed member can widen them for later entries in the same report.
    pub fn member_widths(&self, owner_bytes: usize, size: usize, date: usize) -> (usize, usize) {
        let owners = owner_bytes + 2; // slash and space separating the fields
        let (prev_size, prev_date) = self.columns.get();
        let columns = (prev_size.max(owners + size), prev_date.max(date));
        self.columns.set(columns);
        (columns.0 - owners, columns.1)
    }

    pub fn open(options: &Options, action: Action, archive: &Path) -> Result<Self> {
        let archive_stdout =
            matches!(action, Action::Create | Action::Delete) && archive == Path::new("-");
        let Some(path) = &options.index_file else {
            return Ok(Self::new(if options.to_stdout || archive_stdout {
                Channel::Stderr
            } else {
                Channel::Stdout
            }));
        };
        // Do not truncate an input or archive even if it is reached under a
        // second spelling or through a hard link. Check the opened inode as
        // well as paths, and delay truncation until after that check.
        let path_on_disk = absolute_leaf(path).map_err(|error| open_error(path, error))?;
        let names = std::iter::once(archive)
            .chain(options.archive_tail.iter().map(PathBuf::as_path))
            .filter(|name| {
                *name != Path::new("-") && super::remote::target(options, name).is_none()
            })
            .map(|name| (name.to_owned(), "archive"));
        let state_files = options
            .volumes
            .number_file
            .iter()
            .map(|name| (name.clone(), "volume number file"))
            .chain(match &options.incremental {
                Some(super::incremental::Mode::Listed(name)) => Some((name.clone(), "snapshot")),
                _ => None,
            });
        let write_members = matches!(
            action,
            Action::Create | Action::Append | Action::Update | Action::Concatenate
        );
        let inputs = options
            .members
            .iter()
            .filter(|_| write_members)
            .map(|operand| (operand.directory.join(&operand.name), "source"));
        let protected = names.chain(state_files).chain(inputs).collect::<Vec<_>>();
        for (other, what) in &protected {
            ensure!(
                absolute_leaf(other).ok().as_ref() != Some(&path_on_disk),
                "index file '{}' and {what} refer to the same path",
                path.display()
            );
        }
        let file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)
            .map_err(|error| open_error(path, error))?;
        let metadata = file.metadata().map_err(|error| open_error(path, error))?;
        let identity = inode(&metadata);
        ensure!(
            !options.file_lists.contains_key(&identity),
            "index file '{}' is also a file list",
            path.display()
        );
        for (other, what) in &protected {
            ensure!(
                !fs::metadata(other).is_ok_and(|metadata| inode(&metadata) == identity),
                "index file '{}' and {what} refer to the same file",
                path.display()
            );
        }
        if archive == Path::new("-") && action != Action::Create {
            let input = io::stdin()
                .as_fd()
                .try_clone_to_owned()
                .and_then(|fd| File::from(fd).metadata())?;
            ensure!(
                inode(&input) != identity,
                "index file is also the archive input"
            );
        }
        if archive_stdout || action == Action::Extract && options.to_stdout {
            let output = io::stdout()
                .as_fd()
                .try_clone_to_owned()
                .and_then(|fd| File::from(fd).metadata())?;
            ensure!(
                inode(&output) != identity,
                "index file is also the archive or payload output"
            );
        }
        if metadata.is_file() {
            file.set_len(0).map_err(|error| open_error(path, error))?;
        }
        let resolved = fs::canonicalize(&path_on_disk)
            .ok()
            .filter(|resolved| *resolved != path_on_disk);
        let paths = resolved
            .into_iter()
            .chain(std::iter::once(path_on_disk))
            .collect();
        Ok(Self::new(Channel::Index { file, paths }))
    }

    pub fn paths(&self) -> &[PathBuf] {
        match &self.channel {
            Channel::Index { paths, .. } => paths,
            _ => &[],
        }
    }

    pub fn identity(&self) -> Option<(u64, u64)> {
        match &self.channel {
            Channel::Index { file, .. } => file.metadata().ok().as_ref().map(inode),
            _ => None,
        }
    }
}

impl Write for &Listing {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match &self.channel {
            Channel::Index { file, paths } => {
                let mut output = file;
                output
                    .write(bytes)
                    .map_err(|error| write_error(paths, error))
            }
            Channel::Stdout => io::stdout().lock().write(bytes),
            Channel::Stderr => io::stderr().lock().write(bytes),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match &self.channel {
            Channel::Index { file, paths } => {
                let mut output = file;
                output.flush().map_err(|error| write_error(paths, error))
            }
            Channel::Stdout => io::stdout().lock().flush(),
            Channel::Stderr => io::stderr().lock().flush(),
        }
    }
}

fn write_error(paths: &[PathBuf], error: io::Error) -> io::Error {
    let path = paths.last().expect("index path").display();
    io::Error::new(error.kind(), format!("writing index file {path}: {error}"))
}
