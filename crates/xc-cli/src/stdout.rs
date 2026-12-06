//! Standard output for archive data and listings, and the interrupt handler.

use anyhow::{Context, Result};
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::path::Path;
use xc_core::Sink;

/// Marks an `io::Error` raised because the reader of standard output went
/// away, as in `xc list archive | head`. Only writes through [`Stdout`] carry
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

/// Run `f` with the sink for `dest`: standard output for `-`, otherwise the
/// named file.
pub fn with_sink<T>(dest: &Path, f: impl FnOnce(Sink<'_>) -> Result<T>) -> Result<T> {
    if dest == Path::new("-") {
        let file = xc_core::file_identity(io::stdout().as_fd());
        let mut writer = stdout();
        f(Sink::Stream {
            writer: &mut writer,
            file,
        })
    } else {
        f(Sink::File(dest))
    }
}

extern "C" fn interrupt(_signal: libc::c_int) {
    // Record delivery synchronously. An asynchronous worker can observe
    // SIGINT after the main thread has already published its output.
    xc_core::request_interrupt();
}

/// Install the process-wide SIGINT handler.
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
