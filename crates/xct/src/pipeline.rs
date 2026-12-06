//! Bounded pipe I/O for a filter whose other endpoint is a live archive.
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::fd::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::process::{ChildStdin, ChildStdout};
use std::sync::Arc;

pub(super) struct Cancel(UnixStream);

#[derive(Clone)]
pub(super) struct Watch(Arc<UnixStream>);

impl Cancel {
    pub fn pair() -> io::Result<(Self, Watch)> {
        let (signal, watch) = UnixStream::pair()?;
        Ok((Self(signal), Watch(Arc::new(watch))))
    }

    pub fn stop(&self) {
        let _ = self.0.shutdown(Shutdown::Write);
    }
}

impl Drop for Cancel {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Debug)]
pub(super) struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str("archive filter transfer was stopped")
    }
}

impl std::error::Error for Cancelled {}

fn descriptor(fd: RawFd, events: libc::c_short) -> libc::pollfd {
    libc::pollfd {
        fd,
        events,
        revents: 0,
    }
}

fn poll(descriptors: &mut [libc::pollfd]) -> io::Result<()> {
    loop {
        xc_core::check_interrupt()?;
        // SAFETY: the slice contains initialized pollfd records and lives
        // through the call. The descriptors are owned by active pipe handles.
        if unsafe {
            libc::poll(
                descriptors.as_mut_ptr(),
                descriptors.len() as libc::nfds_t,
                -1,
            )
        } >= 0
        {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

impl Watch {
    fn wait(&self, fd: RawFd, events: libc::c_short) -> io::Result<()> {
        let mut fds = [
            descriptor(fd, events),
            descriptor(self.0.as_raw_fd(), libc::POLLIN),
        ];
        poll(&mut fds)?;
        if fds[1].revents != 0 {
            return Err(io::Error::other(Cancelled));
        }
        Ok(())
    }
}

pub(super) struct PipeReader<R> {
    pipe: R,
    watch: Option<Watch>,
    eof: bool,
}

impl<R> PipeReader<R> {
    pub fn new(pipe: R) -> Self {
        Self {
            pipe,
            watch: None,
            eof: false,
        }
    }

    pub fn watch(&mut self, watch: Option<Watch>) {
        self.watch = watch;
    }

    pub fn eof(&self) -> bool {
        self.eof
    }

    pub fn into_inner(self) -> R {
        self.pipe
    }
}

impl<R: AsRawFd + Read> Read for PipeReader<R> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        if let Some(watch) = &self.watch {
            watch.wait(self.pipe.as_raw_fd(), libc::POLLIN)?;
        }
        let n = self.pipe.read(output)?;
        self.eof = n == 0;
        Ok(n)
    }
}

fn nonblocking(fd: RawFd) -> io::Result<()> {
    // SAFETY: the caller retains its pipe handle during the fcntl calls.
    let current = unsafe { libc::fcntl(fd, libc::F_GETFL) };
    if current == -1 || unsafe { libc::fcntl(fd, libc::F_SETFL, current | libc::O_NONBLOCK) } == -1
    {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(super) struct PipeWriter {
    pipe: ChildStdin,
    watch: Watch,
}

impl PipeWriter {
    pub fn new(pipe: ChildStdin, watch: Watch) -> io::Result<Self> {
        nonblocking(pipe.as_raw_fd())?;
        Ok(Self { pipe, watch })
    }
}

impl Write for PipeWriter {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        loop {
            self.watch.wait(self.pipe.as_raw_fd(), libc::POLLOUT)?;
            match self.pipe.write(data) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                result => return result,
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.pipe.flush()
    }
}

// Distinguish an RMT output failure from a compressor that closed its
// input early, even if the underlying errno for both is EPIPE.
#[derive(Debug)]
struct DestinationError(io::Error);

impl std::fmt::Display for DestinationError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(out)
    }
}

impl std::error::Error for DestinationError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

pub(super) struct Encoder<W> {
    input: ChildStdin,
    output: Option<ChildStdout>,
    destination: W,
}

impl<W: Write> Encoder<W> {
    pub fn new(input: ChildStdin, output: ChildStdout, destination: W) -> io::Result<Self> {
        nonblocking(input.as_raw_fd())?;
        Ok(Self {
            input,
            output: Some(output),
            destination,
        })
    }

    pub fn finish(self) -> io::Result<W> {
        let Self {
            input,
            output,
            mut destination,
        } = self;
        drop(input);
        if let Some(mut output) = output {
            xc_core::copy(&mut output, &mut destination)?;
        }
        Ok(destination)
    }
}

impl<W: Write> Write for Encoder<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        loop {
            let mut fds = [
                descriptor(self.input.as_raw_fd(), libc::POLLOUT),
                descriptor(
                    self.output.as_ref().map_or(-1, AsRawFd::as_raw_fd),
                    libc::POLLIN,
                ),
            ];
            poll(&mut fds)?;
            if fds[1].revents != 0 {
                let mut buffer = [0; 16 * 1024];
                let n = self.output.as_mut().unwrap().read(&mut buffer)?;
                if n == 0 {
                    self.output = None;
                } else {
                    self.destination
                        .write_all(&buffer[..n])
                        .map_err(|e| io::Error::other(DestinationError(e)))?;
                }
            }
            if fds[0].revents != 0 {
                match self.input.write(data) {
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                    result => return result,
                }
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.input.flush()
    }
}
