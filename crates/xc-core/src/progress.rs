//! Progress reporting. Long operations report to an [`Observer`] that the
//! caller supplies; the engine itself never draws anything. A default
//! [`Progress`] reports nowhere.

use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::Arc;

/// Receives progress reports from an operation. Every method is called on the
/// thread that runs the operation, but an observer may be shared with other
/// threads, such as a UI thread that reads its counters.
pub trait Observer: Send + Sync {
    /// Work is starting. `total` is the expected number of input bytes, when known.
    fn start(&self, total: Option<u64>);
    /// A new member or file is being read. `size` is its expected length, when known.
    fn file(&self, path: &Path, size: Option<u64>);
    /// The current file has been read completely.
    fn file_done(&self);
    /// `bytes` more input bytes were read for the current file.
    fn input(&self, bytes: u64);
    /// An external program has consumed `bytes` input bytes in total so far.
    fn external_input(&self, bytes: u64);
    /// `bytes` more output bytes were written.
    fn output(&self, bytes: u64);
    /// The operation entered a named phase, such as "Verifying".
    fn phase(&self, phase: &'static str);
    /// From now on an external program does the work, so live rates are unknown.
    fn external(&self, phase: &'static str);
    /// The operation completed.
    fn finish(&self);
}

/// A cheap, clonable handle to an optional [`Observer`].
#[derive(Clone, Default)]
pub struct Progress(Option<Arc<dyn Observer>>);

impl Progress {
    /// Report to `observer`.
    pub fn new(observer: Arc<dyn Observer>) -> Self {
        Self(Some(observer))
    }

    fn with(&self, f: impl FnOnce(&dyn Observer)) {
        if let Some(observer) = &self.0 {
            f(observer.as_ref());
        }
    }

    pub fn start(&self, total: Option<u64>) {
        self.with(|o| o.start(total));
    }

    pub fn file(&self, path: &Path, size: Option<u64>) {
        self.with(|o| o.file(path, size));
    }

    pub fn file_done(&self) {
        self.with(|o| o.file_done());
    }

    fn add_input(&self, bytes: u64) {
        if bytes != 0 {
            self.with(|o| o.input(bytes));
        }
    }

    pub fn external_input(&self, bytes: u64) {
        self.with(|o| o.external_input(bytes));
    }

    fn add_output(&self, bytes: u64) {
        self.with(|o| o.output(bytes));
    }

    pub fn phase(&self, phase: &'static str) {
        self.with(|o| o.phase(phase));
    }

    pub fn external(&self, phase: &'static str) {
        self.with(|o| o.external(phase));
    }

    pub fn finish(&self) {
        self.with(|o| o.finish());
    }

    /// Count bytes read through `inner` as input of the current file.
    pub fn reader<R>(&self, inner: R) -> Input<R> {
        Input {
            inner,
            progress: self.clone(),
        }
    }

    /// Count bytes written through `inner` as output.
    pub fn writer<W>(&self, inner: W) -> Output<W> {
        Output {
            inner,
            progress: self.clone(),
        }
    }
}

pub struct Input<R> {
    pub inner: R,
    progress: Progress,
}

impl<R: Read> Read for Input<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        crate::check_interrupt()?;
        let n = self.inner.read(buf)?;
        self.progress.add_input(n as u64);
        Ok(n)
    }
}

pub struct Output<W> {
    inner: W,
    progress: Progress,
}

impl<W: Write> Write for Output<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        crate::check_interrupt()?;
        let n = self.inner.write(buf)?;
        self.progress.add_output(n as u64);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}
