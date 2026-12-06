pub mod archive;
pub mod codec;
pub mod entry;
mod mutation;
mod native;
pub mod progress;
pub mod tarball;
pub mod tarcli;

use anyhow::{Context, Result, bail};
use std::fs::{self, File};
use std::io::{self, BufReader, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

static INTERRUPTED: AtomicBool = AtomicBool::new(false);

extern "C" fn interrupt(_signal: libc::c_int) {
    // Record delivery synchronously. An asynchronous worker can observe
    // SIGINT after the main thread has already published its output.
    INTERRUPTED.store(true, Ordering::Relaxed);
}

/// Install the process-wide SIGINT handler used by the xc CLI.
pub fn install_interrupt_handler() -> Result<()> {
    // SAFETY: sigaction copies a live structure. The C ABI handler only
    // performs a lock-free atomic store and does not touch I/O or locks.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = interrupt as *const () as _;
        action.sa_flags = libc::SA_RESTART;
        libc::sigemptyset(&mut action.sa_mask);
        if libc::sigaction(libc::SIGINT, &action, std::ptr::null_mut()) != 0 {
            return Err(io::Error::last_os_error()).context("installing interrupt handler");
        }
    }
    Ok(())
}

pub fn check_interrupt() -> io::Result<()> {
    if INTERRUPTED.load(Ordering::Relaxed) {
        // std::io::copy retries Interrupted errors.
        Err(io::Error::other("interrupted"))
    } else {
        Ok(())
    }
}

pub fn parent_of(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

pub fn open_input(path: &Path) -> Result<BufReader<Box<dyn Read>>> {
    let reader: Box<dyn Read> = if path == Path::new("-") {
        Box::new(io::stdin())
    } else {
        Box::new(File::open(path).with_context(|| format!("opening {}", path.display()))?)
    };
    Ok(BufReader::new(reader))
}

pub fn probe<R: Read>(mut input: R) -> Result<(Vec<u8>, impl Read)> {
    let mut prefix = Vec::with_capacity(8);
    (&mut input).take(8).read_to_end(&mut prefix)?;
    Ok((prefix.clone(), io::Cursor::new(prefix).chain(input)))
}

/// Marks an `io::Error` raised because the reader of standard output went
/// away, as in `xc list archive | head`. Only writes through [`stdout`] carry
/// it, so a broken pipe to a helper process stays an ordinary error.
#[derive(Debug)]
pub struct StdoutClosed;

impl std::fmt::Display for StdoutClosed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("standard output was closed by its reader")
    }
}

impl std::error::Error for StdoutClosed {}

/// Standard output that reports a closed pipe as [`StdoutClosed`].
pub struct Stdout(io::StdoutLock<'static>);

/// Lock standard output for writing archive data or listings.
pub fn stdout() -> Stdout {
    Stdout(io::stdout().lock())
}

fn mark_closed(error: io::Error) -> io::Error {
    if error.kind() == io::ErrorKind::BrokenPipe {
        io::Error::new(io::ErrorKind::BrokenPipe, StdoutClosed)
    } else {
        error
    }
}

impl Write for Stdout {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.write(buf).map_err(mark_closed)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.flush().map_err(mark_closed)
    }
}

/// Whether `error` comes from standard output's reader closing the pipe.
/// The marker can sit inside an `io::Error` that encoders and libarchive
/// pass along unchanged, so each cause is checked for both forms.
pub fn is_stdout_closed(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.is::<StdoutClosed>()
            || cause
                .downcast_ref::<io::Error>()
                .and_then(io::Error::get_ref)
                .is_some_and(|inner| inner.is::<StdoutClosed>())
    })
}

pub fn write_output(
    dest: &Path,
    overwrite: bool,
    write: impl FnOnce(&mut dyn Write) -> Result<()>,
) -> Result<()> {
    if dest == Path::new("-") {
        let mut stdout = stdout();
        write(&mut stdout)?;
        stdout.flush()?;
        check_interrupt()?;
        return Ok(());
    }
    if !overwrite && fs::symlink_metadata(dest).is_ok() {
        bail!(
            "{} already exists (use --overwrite to replace it)",
            dest.display()
        );
    }
    let mut tmp = tempfile::NamedTempFile::new_in(parent_of(dest))
        .with_context(|| format!("creating temporary output for {}", dest.display()))?;
    write(tmp.as_file_mut())?;
    tmp.as_file_mut().flush()?;
    check_interrupt()?;
    let persisted = if overwrite {
        tmp.persist(dest)
    } else {
        tmp.persist_noclobber(dest)
    };
    // PersistError owns the temporary file. Drop it here, even if a CLI
    // reports the error and exits without running its remaining destructors.
    persisted
        .map_err(|error| error.error)
        .with_context(|| format!("publishing {}", dest.display()))?;
    Ok(())
}

pub(crate) fn redirected_stdout_inode() -> Option<(u64, u64)> {
    let fd = io::stdout().as_fd().try_clone_to_owned().ok()?;
    let metadata = File::from(fd).metadata().ok()?;
    metadata.is_file().then(|| (metadata.dev(), metadata.ino()))
}

pub fn canonical_output(dest: &Path) -> Result<Option<PathBuf>> {
    if dest == Path::new("-") {
        Ok(None)
    } else {
        let name = dest.file_name().context("archive must be a file")?;
        Ok(Some(fs::canonicalize(parent_of(dest))?.join(name)))
    }
}

pub fn copy(input: &mut dyn Read, output: &mut dyn Write) -> io::Result<u64> {
    let mut count = 0;
    let mut buf = [0u8; 64 * 1024];
    loop {
        check_interrupt()?;
        let n = match input.read(&mut buf) {
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if n == 0 {
            return Ok(count);
        }
        output.write_all(&buf[..n])?;
        count += n as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn named_archive_publication_does_not_clobber_a_late_destination() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let destination = directory.path().join("archive");
        let result = write_output(&destination, false, |output| {
            output.write_all(b"unpublished archive")?;
            assert!(!destination.exists());
            fs::write(&destination, b"late file")?;
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(fs::read(destination)?, b"late file");
        assert_eq!(fs::read_dir(directory.path())?.count(), 1);
        Ok(())
    }
}
