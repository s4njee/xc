//! GNU rmt client. Archive names and payloads travel over its framed byte
//! protocol, not as arguments to the command interpreter on the remote host.
use super::commands::{Running, check_status};
use super::pipeline::{PipeReader, Watch};
use super::record::{Padding, write_zstd_padding};
use super::{Options, fatal, listing};
use anyhow::{Context, Result, ensure};
use std::borrow::BorrowMut;
use std::ffi::{OsStr, OsString};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::process::{ChildStdin, ChildStdout, Command, Stdio};
use xc_core::tarball::input::MediaLength;

#[derive(Default)]
pub(super) struct Config {
    pub shell: Option<OsString>,
    pub server: Option<OsString>,
}

pub(super) struct Target<'a> {
    host: &'a OsStr,
    login: Option<&'a OsStr>,
    file: &'a [u8],
}

pub(super) fn target<'a>(options: &Options, path: &'a Path) -> Option<Target<'a>> {
    if options.force_local {
        return None;
    }
    let name = path.as_os_str().as_bytes();
    let colon = name.iter().position(|&b| b == b':')?;
    let authority = &name[..colon];
    if authority.is_empty() || authority.contains(&b'/') {
        return None;
    }
    let (login, host) = authority
        .iter()
        .position(|&b| b == b'@')
        .map_or((None, authority), |at| {
            let login = &authority[..at];
            (
                (!login.is_empty()).then(|| OsStr::from_bytes(login)),
                &authority[at + 1..],
            )
        });
    Some(Target {
        host: OsStr::from_bytes(host),
        login,
        file: &name[colon + 1..],
    })
}

#[derive(Clone, Copy)]
pub(super) enum Access {
    Read,
    Create,
    ReadWrite,
    ReadWriteExisting,
}

impl Access {
    fn flags(self) -> (libc::c_int, &'static str) {
        match self {
            Self::Read => (libc::O_RDONLY, "O_RDONLY"),
            Self::Create => (libc::O_WRONLY | libc::O_CREAT, "O_WRONLY|O_CREAT"),
            Self::ReadWrite => (libc::O_RDWR | libc::O_CREAT, "O_RDWR|O_CREAT"),
            Self::ReadWriteExisting => (libc::O_RDWR, "O_RDWR"),
        }
    }
}

pub(super) struct Remote {
    command: ChildStdin,
    response: BufReader<PipeReader<ChildStdout>>,
    child: Running,
    usable: bool,
    limit: usize,
    length: Option<u64>,
    position: u64,
}

#[derive(Debug)]
pub(super) struct OpenFailure {
    name: String,
    pub error: io::Error,
}

impl std::fmt::Display for OpenFailure {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            out,
            "{}: Cannot open: {}\nxct: Error is not recoverable: exiting now",
            self.name,
            listing::io_reason(&self.error)
        )
    }
}

impl std::error::Error for OpenFailure {}

impl Remote {
    pub fn open(options: &Options, archive: &Path, access: Access) -> Result<Self> {
        let target = target(options, archive).context("archive is not a remote path")?;
        ensure!(
            !archive
                .as_os_str()
                .as_bytes()
                .iter()
                .any(|&b| matches!(b, 0 | b'\n')),
            "remote archive name contains a protocol delimiter"
        );
        ensure!(
            !target.host.is_empty() && !target.host.as_bytes().starts_with(b"-"),
            "invalid remote archive host"
        );
        let helper = options.remote.shell.as_deref().unwrap_or(OsStr::new("ssh"));
        let server = options
            .remote
            .server
            .as_deref()
            .unwrap_or(OsStr::new("/usr/libexec/rmt"));
        let mut command = Command::new(helper);
        command.arg(target.host);
        if let Some(login) = target.login {
            command.arg("-l").arg(login);
        }
        let mut child = Running::new(
            command
                .arg(server)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .with_context(|| {
                    format!(
                        "starting remote archive transport {}",
                        helper.to_string_lossy()
                    )
                })?,
        );
        let mut remote = Self {
            command: child
                .child()
                .stdin
                .take()
                .context("missing remote command pipe")?,
            response: BufReader::new(PipeReader::new(
                child
                    .child()
                    .stdout
                    .take()
                    .context("missing remote response pipe")?,
            )),
            child,
            usable: true,
            limit: options.record_size,
            length: None,
            position: 0,
        };
        let (numeric, symbolic) = access.flags();
        let reply = remote.exchange(|pipe| {
            pipe.write_all(b"O")?;
            pipe.write_all(target.file)?;
            write!(pipe, "\n{numeric} {symbolic}\n")
        });
        match reply {
            Ok(Reply::Count(0)) => Ok(remote),
            Ok(Reply::Count(_)) => Err(fatal(format!(
                "{}: invalid remote open response",
                archive.display()
            ))),
            reply => {
                let mut name = Vec::new();
                options.quoting.diagnostic(&mut name, archive)?;
                let name = String::from_utf8_lossy(&name).into_owned();
                match reply {
                    Ok(Reply::Error { error, .. }) => Err(OpenFailure { name, error }.into()),
                    Err(error) => Err(fatal(format!(
                        "{name}: Cannot open: {}",
                        listing::io_reason(&error)
                    ))),
                    _ => unreachable!(),
                }
            }
        }
    }

    fn request(&mut self, send: impl FnOnce(&mut ChildStdin) -> io::Result<()>) -> io::Result<u64> {
        if !self.usable {
            return Err(io::Error::other("remote archive session failed"));
        }
        let result = self.exchange(send);
        match result {
            Ok(Reply::Count(count)) => Ok(count),
            Ok(Reply::Error { fatal, error }) => {
                self.usable = !fatal;
                Err(error)
            }
            Err(error) => {
                self.usable = false;
                Err(error)
            }
        }
    }

    fn exchange(
        &mut self,
        send: impl FnOnce(&mut ChildStdin) -> io::Result<()>,
    ) -> io::Result<Reply> {
        xc_core::check_interrupt()?;
        send(&mut self.command)?;
        let mut line = Vec::new();
        bounded_line(&mut self.response, &mut line)?;
        let Some((&kind, bytes)) = line.split_first() else {
            return Err(protocol("empty remote archive response"));
        };
        let number = std::str::from_utf8(bytes)
            .ok()
            .filter(|text| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|text| text.parse::<u64>().ok())
            .ok_or_else(|| protocol("invalid remote archive response number"))?;
        match kind {
            b'A' => Ok(Reply::Count(number)),
            b'E' | b'F' => {
                let errno = i32::try_from(number).map_err(|_| protocol("invalid remote errno"))?;
                let error_kind = io::Error::from_raw_os_error(errno).kind();
                bounded_line(&mut self.response, &mut line)?;
                let reason = String::from_utf8_lossy(&line).into_owned();
                Ok(Reply::Error {
                    fatal: kind == b'F',
                    error: io::Error::new(error_kind, ServerError { errno, reason }),
                })
            }
            _ => Err(protocol("invalid remote archive response type")),
        }
    }

    pub fn finish(mut self) -> Result<()> {
        // A worker that finished feeding a filter has no pending reader.
        // Its cancellation token should not apply to this final handshake.
        self.response.get_mut().watch(None);
        ensure!(
            self.request(|pipe| pipe.write_all(b"C\n"))
                .context("closing remote archive")?
                == 0,
            "invalid remote close response"
        );
        let Self {
            command,
            response,
            child,
            ..
        } = self;
        drop(command);
        drop(response);
        check_status(child.wait()?).context("remote archive transport failed")
    }

    pub fn measure(&mut self) -> io::Result<bool> {
        match self.seek(SeekFrom::End(0)) {
            Ok(_) => Ok(true),
            Err(_) if self.usable => Ok(false),
            Err(error) => Err(error),
        }
    }

    pub fn position(&self) -> u64 {
        self.position
    }

    pub fn watch_reads(&mut self, watch: Watch) {
        self.response.get_mut().watch(Some(watch));
    }

    pub(super) fn seek_to(&mut self, position: u64) -> io::Result<()> {
        if self.position != position && self.seek(SeekFrom::Start(position))? != position {
            return Err(protocol(
                "remote archive seek returned an unexpected position",
            ));
        }
        Ok(())
    }

    pub fn rewind_for_verify(&mut self) -> io::Result<()> {
        // GNU tar first backspaces one file mark (Linux MTBSF), including
        // one retry on EIO. Regular files then use the seek fallback.
        match self.request(|pipe| pipe.write_all(b"I2\n1\n")) {
            Ok(_) => return Ok(()),
            Err(error) if !self.usable => return Err(error),
            Err(error) if server_errno(&error) == Some(libc::EIO) => {
                match self.request(|pipe| pipe.write_all(b"I2\n1\n")) {
                    Ok(_) => return Ok(()),
                    Err(error) if !self.usable => return Err(error),
                    _ => {}
                }
            }
            _ => {}
        }
        if self.seek(SeekFrom::Start(0))? == 0 {
            Ok(())
        } else {
            Err(protocol("remote archive did not rewind to the start"))
        }
    }

    pub fn refused_seek(&self, error: &io::Error) -> bool {
        self.usable && server_errno(error).is_some()
    }

    pub fn end_of_media_on_read(&self, error: &io::Error) -> bool {
        // An E28 response is a tape end-of-media indication in GNU
        // multi-volume reads. F28 is a fatal protocol response instead.
        self.usable && server_errno(error) == Some(libc::ENOSPC)
    }

    fn send_write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let size = bytes.len().min(self.limit);
        if size == 0 {
            return Ok(0);
        }
        let written = self.request(|pipe| {
            writeln!(pipe, "W{size}")?;
            pipe.write_all(&bytes[..size])
        })?;
        if written > size as u64 {
            self.usable = false;
            return Err(protocol("remote archive write exceeds requested size"));
        }
        self.position = self.position.saturating_add(written);
        Ok(written as usize)
    }

    pub fn write_volume_record(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match self.send_write(bytes) {
            Err(error)
                if self.usable
                    && matches!(
                        server_errno(&error),
                        Some(libc::ENOSPC | libc::EIO | libc::ENXIO)
                    ) =>
            {
                // The RMT server didn't acknowledge any bytes, but the
                // session remains open so we can close the exhausted medium.
                Ok(0)
            }
            result => result,
        }
    }
}

#[derive(Debug)]
struct ServerError {
    errno: libc::c_int,
    reason: String,
}

impl std::fmt::Display for ServerError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(&self.reason)
    }
}

impl std::error::Error for ServerError {}

fn server_errno(error: &io::Error) -> Option<libc::c_int> {
    Some(error.get_ref()?.downcast_ref::<ServerError>()?.errno)
}

impl Seek for Remote {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        let (whence, offset) = match pos {
            SeekFrom::Start(value) => (
                0,
                i64::try_from(value).map_err(|_| protocol("remote seek offset out of range"))?,
            ),
            SeekFrom::Current(value) => (1, value),
            SeekFrom::End(value) => (2, value),
        };
        let position = self.request(|pipe| write!(pipe, "L{whence}\n{offset}\n"))?;
        self.position = position;
        if pos == SeekFrom::End(0) {
            self.length = Some(position);
        }
        Ok(position)
    }
}

impl MediaLength for Remote {
    fn media_length(&self) -> io::Result<u64> {
        self.length
            .ok_or_else(|| protocol("remote archive length has not been measured"))
    }
}

enum Reply {
    Count(u64),
    Error { fatal: bool, error: io::Error },
}

fn protocol(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

fn bounded_line(reader: &mut impl BufRead, line: &mut Vec<u8>) -> io::Result<()> {
    const MAX_RESPONSE: u64 = 4096;
    line.clear();
    let n = reader.take(MAX_RESPONSE + 1).read_until(b'\n', line)?;
    if n == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "remote archive transport closed",
        ));
    }
    if n as u64 > MAX_RESPONSE || line.pop() != Some(b'\n') {
        return Err(protocol("invalid or overlong remote archive response"));
    }
    Ok(())
}

impl Read for Remote {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let size = out.len().min(self.limit);
        if size == 0 {
            return Ok(0);
        }
        let count = self.request(|pipe| writeln!(pipe, "R{size}"))?;
        if count > size as u64 {
            self.usable = false;
            return Err(protocol("remote archive read exceeds requested size"));
        }
        let count = count as usize;
        if let Err(error) = self.response.read_exact(&mut out[..count]) {
            self.usable = false;
            return Err(error);
        }
        self.position = self.position.saturating_add(count as u64);
        Ok(count)
    }
}

impl Write for Remote {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let size = bytes.len().min(self.limit);
        let written = self
            .send_write(bytes)
            .inspect_err(|_| self.usable = false)?;
        if written != size {
            self.usable = false;
            return Err(protocol("remote archive write did not complete"));
        }
        Ok(size)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.command.flush()
    }
}

// An encoder flush need not end a physical archive record. GNU tar pads
// the final compressed record before sending it to the remote device.
pub(super) struct Records<R> {
    remote: R,
    pending: Vec<u8>,
    limit: usize,
    written_to: u64,
    failed: bool,
}

impl<R: BorrowMut<Remote>> Records<R> {
    pub fn new(mut remote: R) -> Self {
        let limit = remote.borrow_mut().limit;
        let written_to = remote.borrow_mut().position();
        Self {
            pending: Vec::with_capacity(limit),
            remote,
            limit,
            written_to,
            failed: false,
        }
    }

    pub fn position(&self) -> u64 {
        self.written_to + self.pending.len() as u64
    }

    fn write_record(&mut self) -> io::Result<()> {
        if self.failed {
            return Err(io::Error::other("remote archive record already failed"));
        }
        let remote = self.remote.borrow_mut();
        let result = remote
            .seek_to(self.written_to)
            .and_then(|()| remote.write_all(&self.pending));
        self.failed = result.is_err();
        result?;
        self.written_to = remote.position();
        self.pending.clear();
        Ok(())
    }

    pub fn finish(mut self, padding: impl Into<Padding>) -> io::Result<R> {
        if self.pending.is_empty() {
            return Ok(self.remote);
        }
        match padding.into() {
            Padding::None => self.write_record()?,
            Padding::ZstdFrame => {
                // Raw zero padding is not a valid Zstandard stream. Emit a
                // skippable frame so GNU tar's zstd helper accepts the media.
                let rest = self.limit - self.pending.len();
                let pad = if rest >= 8 { rest } else { rest + self.limit };
                write_zstd_padding(&mut self, pad)?;
                debug_assert!(self.pending.is_empty());
            }
            Padding::Zeros => {
                self.pending.resize(self.limit, 0);
                self.write_record()?;
            }
        }
        Ok(self.remote)
    }
}

impl Records<Remote> {
    pub fn edit(mut remote: Remote, offset: u64) -> Result<Self> {
        let head = offset % remote.limit as u64;
        let start = offset - head;
        remote.seek_to(start)?;
        let mut prefix = vec![0; head as usize];
        remote.read_exact(&mut prefix)?;
        remote.seek_to(start)?;
        let mut out = Self::new(remote);
        out.pending.extend_from_slice(&prefix);
        Ok(out)
    }
}

impl<R: BorrowMut<Remote>> Write for Records<R> {
    fn write(&mut self, src: &[u8]) -> io::Result<usize> {
        let count = src.len().min(self.limit - self.pending.len());
        self.pending.extend_from_slice(&src[..count]);
        if self.pending.len() == self.limit {
            self.write_record()?;
        }
        Ok(count)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
