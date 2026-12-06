//! Legacy drive selection and record I/O for Linux magnetic tape devices.
use super::checkpoint;
use super::record::{Padding, write_zstd_padding};
use super::usage;
use anyhow::{Context, Result, ensure};
use std::cell::Cell;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, IntoRawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;
use xc_core::codec::Filter;
use xc_core::tarball::{IndexedMember, PaxOptions, index_stream};

unsafe extern "C" {
    fn xc_is_tape_device(fd: libc::c_int) -> libc::c_int;
    fn xc_tape_start_file(fd: libc::c_int) -> libc::c_int;
    fn xc_tape_seek_file(fd: libc::c_int, file: libc::c_int) -> libc::c_int;
    fn xc_tape_block_size(fd: libc::c_int) -> libc::c_int;
    fn xc_tape_backspace_records(fd: libc::c_int, count: libc::c_int) -> libc::c_int;
}

pub(super) fn is_device(file: &File) -> bool {
    // SAFETY: the C shim uses the target's mtio header and file stays open.
    unsafe { xc_is_tape_device(file.as_raw_fd()) != 0 }
}

pub(super) fn close(file: File) -> io::Result<()> {
    // SAFETY: consume the owner before close, so this descriptor is closed
    // once. Linux relinquishes the descriptor even when close reports EINTR.
    if unsafe { libc::close(file.into_raw_fd()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct TapeFile(libc::c_int);

impl TapeFile {
    fn current(file: &File) -> io::Result<Self> {
        // SAFETY: the tape descriptor stays open for the duration of ioctl.
        let number = unsafe { xc_tape_start_file(file.as_raw_fd()) };
        if number < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(number))
    }

    fn position(self, file: &File) -> io::Result<()> {
        xc_core::check_interrupt()?;
        // SAFETY: the tape descriptor stays open for both ioctls.
        if unsafe { xc_tape_seek_file(file.as_raw_fd(), self.0) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

pub(super) fn buffer(size: usize) -> io::Result<Vec<u8>> {
    let mut buffer = Vec::new();
    buffer.try_reserve_exact(size).map_err(io::Error::other)?;
    Ok(buffer)
}

pub(super) struct Reader<R> {
    inner: R,
    record: Vec<u8>,
    next: usize,
    end: usize,
    filemark: bool,
    read_from_media: u64,
    history: Option<(Vec<u8>, usize)>,
}

impl<R: Read> Reader<R> {
    pub fn new(inner: R, record_size: usize) -> io::Result<Self> {
        let mut record = buffer(record_size)?;
        record.resize(record_size, 0);
        Ok(Self {
            inner,
            record,
            next: 0,
            end: 0,
            filemark: false,
            read_from_media: 0,
            history: None,
        })
    }

    pub fn into_inner(self) -> R {
        self.inner
    }

    pub fn get_mut(&mut self) -> &mut R {
        &mut self.inner
    }

    pub fn bytes_read(&self) -> u64 {
        self.read_from_media
    }

    fn prepare(&mut self) -> io::Result<()> {
        if self.next == self.end && !self.filemark {
            xc_core::check_interrupt()?;
            if let Some((previous, size)) = &mut self.history {
                std::mem::swap(previous, &mut self.record);
                *size = self.end;
            }
            // Never send the consumer's smaller buffer to the drive. For a
            // variable-block tape even an eight-byte probe could lose a record.
            self.end = self.inner.read(&mut self.record)?;
            self.read_from_media += self.end as u64;
            self.next = 0;
            self.filemark = self.end == 0;
        }
        Ok(())
    }
}

impl<R: Read> Read for Reader<R> {
    fn read(&mut self, dest: &mut [u8]) -> io::Result<usize> {
        if dest.is_empty() || self.filemark {
            return Ok(0);
        }
        self.prepare()?;
        let size = dest.len().min(self.end - self.next);
        dest[..size].copy_from_slice(&self.record[self.next..self.next + size]);
        self.next += size;
        Ok(size)
    }
}

impl Reader<File> {
    pub fn rewrite_record(self, marker: u64, record_size: usize) -> Result<(File, Vec<u8>)> {
        let origin = self.bytes_read() - self.end as u64;
        let prefix_len = marker
            .checked_sub(origin)
            .and_then(|offset| usize::try_from(offset).ok())
            .filter(|&offset| !self.filemark && offset % 512 == 0 && offset < self.end)
            .context("end of archive is not in the retained tape record")?;
        backspace(&self.inner, record_size, 1, self.end as u64)?;
        Ok((self.inner, self.record[..prefix_len].to_vec()))
    }
}

fn backspace(
    file: &File,
    record_size: usize,
    physical_records: u64,
    physical_bytes: u64,
) -> Result<()> {
    let fd = file.as_raw_fd();
    // SAFETY: both ioctls act on the still-owned tape descriptor.
    let fixed = unsafe { xc_tape_block_size(fd) };
    if fixed < 0 {
        return Err(io::Error::last_os_error()).context("reading the tape block size");
    }
    let count = if fixed == 0 {
        physical_records
    } else {
        let fixed = fixed as u64;
        ensure!(
            physical_bytes % fixed == 0 && record_size as u64 % fixed == 0,
            "blocking factor does not match the tape's fixed block size"
        );
        physical_bytes / fixed
    };
    let count = libc::c_int::try_from(count).context("tape backspace count overflow")?;
    xc_core::check_interrupt()?;
    // Do not retry a failed backspace. A driver may have moved by part
    // of the requested count even when it reports a failure.
    if unsafe { xc_tape_backspace_records(fd, count) } < 0 {
        return Err(io::Error::last_os_error())
            .context("backspacing to the tape archive's rewrite record");
    }
    Ok(())
}

pub(super) struct EditPoint {
    file: File,
    pub marker: u64,
    location: EditLocation,
    verification: Option<io::Result<TapeFile>>,
}

enum EditLocation {
    TapeFile {
        start: TapeFile,
        verify_bytes: u64,
    },
    Records {
        origin: u64,
        prefix: Vec<u8>,
        physical_records: u64,
        physical_bytes: u64,
    },
}

struct Capture<'a, R> {
    input: R,
    copy: &'a mut File,
}

impl<R: Read> Read for Capture<'_, R> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let count = self.input.read(output)?;
        self.copy.write_all(&output[..count])?;
        Ok(count)
    }
}

struct ScanInput<'a, 'run> {
    file: File,
    checkpoint: Option<&'a checkpoint::Run<'run>>,
    end: &'a Cell<bool>,
}

impl Read for ScanInput<'_, '_> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        let report = self.checkpoint.filter(|_| !self.end.get());
        if let Some(run) = report {
            run.before_record(false)?;
        }
        let count = self.file.read(output)?;
        if let Some(run) = report {
            run.committed(false, count as u64);
        }
        Ok(count)
    }
}

impl EditPoint {
    pub fn scan(
        file: File,
        record_size: usize,
        pax: &PaxOptions,
        guard_label: bool,
        snapshot: Option<&mut File>,
        verify: bool,
        checkpoint: Option<&checkpoint::Run<'_>>,
    ) -> Result<(Self, Vec<IndexedMember>)> {
        let (delete_origin, verification) = if snapshot.is_some() {
            let origin =
                TapeFile::current(&file).context("locating the tape file before deletion")?;
            (Some(origin), verify.then_some(Ok(origin)))
        } else {
            (None, verify.then(|| TapeFile::current(&file)))
        };
        let end = Cell::new(false);
        let member = |member: &IndexedMember| {
            if let Some(run) = checkpoint.filter(|_| delete_origin.is_none() && !member.global) {
                run.set_format(super::hooks::format(member.style));
            }
        };
        let mut reader = Reader::new(
            ScanInput {
                file,
                checkpoint,
                end: &end,
            },
            record_size,
        )?;
        if snapshot.is_none() {
            let mut previous = buffer(record_size)?;
            previous.resize(record_size, 0);
            reader.history = Some((previous, 0));
        }
        reader.prepare()?;
        ensure!(
            Filter::detect(&reader.record[..reader.end]) == Filter::None,
            "cannot modify a compressed archive"
        );
        if let Some((copy, origin)) = snapshot.zip(delete_origin) {
            // Tape writes discard the old suffix on many drives. Capture
            // the old archive completely before replacing any of its bytes.
            let (members, marker) = index_stream(
                Capture {
                    input: &mut reader,
                    copy,
                },
                pax,
                guard_label,
                member,
                || {},
            )
            .context("staging tape archive before deletion")?;
            let verify_bytes = reader.bytes_read();
            let mut tail = [0; 8192];
            loop {
                let size = reader.read(&mut tail)?;
                if size == 0 {
                    break;
                }
                ensure!(
                    tail[..size].iter().all(|&byte| byte == 0),
                    "unexpected data after end of tape archive"
                );
            }
            return Ok((
                Self {
                    marker,
                    file: reader.into_inner().file,
                    location: EditLocation::TapeFile {
                        start: origin,
                        verify_bytes,
                    },
                    verification,
                },
                members,
            ));
        }
        let (members, marker) =
            index_stream(&mut reader, pax, guard_label, member, || end.set(true))?;
        ensure!(
            !reader.filemark,
            "archive ends at a tape filemark before its tar end markers"
        );
        let current = reader.bytes_read() - reader.end as u64;
        let (origin, block, physical_records) = if marker >= current {
            (current, &reader.record[..reader.end], 1)
        } else {
            // The first zero block was the last block of the previous
            // record. Reading the second zero advanced the tape once more.
            let (previous, size) = reader.history.as_ref().unwrap();
            (current - *size as u64, &previous[..*size], 2)
        };
        let prefix_len = marker
            .checked_sub(origin)
            .and_then(|size| usize::try_from(size).ok())
            .filter(|&size| size < block.len() && size % 512 == 0)
            .context("end of archive is not on a tar block in the retained tape record")?;
        let point = Self {
            marker,
            location: EditLocation::Records {
                origin,
                prefix: block[..prefix_len].to_vec(),
                physical_records,
                physical_bytes: reader.bytes_read() - origin,
            },
            file: reader.into_inner().file,
            verification,
        };
        Ok((point, members))
    }

    pub fn begin(self, record_size: usize) -> Result<(Writer, u64)> {
        let mut writer = Writer::new(self.file, record_size, false)?;
        writer.verification = self.verification;
        let (origin, prefix, physical_records, physical_bytes) = match self.location {
            EditLocation::TapeFile { start, .. } => {
                start
                    .position(&writer.file)
                    .context("returning to the start of the staged tape archive")?;
                return Ok((writer, 0));
            }
            EditLocation::Records {
                origin,
                prefix,
                physical_records,
                physical_bytes,
            } => (origin, prefix, physical_records, physical_bytes),
        };
        backspace(&writer.file, record_size, physical_records, physical_bytes)?;
        writer.write_all(&prefix)?;
        Ok((writer, origin))
    }

    pub fn close(self) -> io::Result<()> {
        close(self.file)
    }

    pub fn unchanged(self) -> Result<Written> {
        let EditLocation::TapeFile { verify_bytes, .. } = self.location else {
            anyhow::bail!("tape position was not recorded for deletion");
        };
        Ok(Written {
            file: self.file,
            bytes: verify_bytes,
            verification: self.verification,
        })
    }
}

pub(super) struct Writer {
    file: File,
    record: Vec<u8>,
    size: usize,
    written: u64,
    failed: bool,
    verification: Option<io::Result<TapeFile>>,
}

pub(super) struct Written {
    pub file: File,
    pub bytes: u64,
    verification: Option<io::Result<TapeFile>>,
}

impl Written {
    pub fn position_for_verify(&mut self) -> io::Result<()> {
        // Rewind and return to the original tape file, not just to a
        // plausible archive with the same size earlier on the tape.
        let start = self.verification.take().ok_or_else(|| {
            io::Error::other("the original tape file position was not recorded")
        })??;
        start.position(&self.file)
    }
}

impl Writer {
    pub fn new(file: File, record_size: usize, verify: bool) -> io::Result<Self> {
        let verification = verify.then(|| TapeFile::current(&file));
        Ok(Self {
            file,
            record: buffer(record_size)?,
            size: record_size,
            written: 0,
            failed: false,
            verification,
        })
    }

    fn send_record(&mut self) -> io::Result<()> {
        if self.failed {
            return Err(io::Error::other("tape write already failed"));
        }
        let written = loop {
            xc_core::check_interrupt()?;
            match self.file.write(&self.record) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                result => break result,
            }
        }
        .inspect_err(|_| self.failed = true)?;
        if written != self.record.len() {
            self.failed = true;
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "short tape record write",
            ));
        }
        self.written += written as u64;
        self.record.clear();
        Ok(())
    }

    pub fn finish(mut self, padding: Padding) -> io::Result<Written> {
        if !self.record.is_empty() {
            match padding {
                Padding::None => self.send_record()?,
                Padding::Zeros => {
                    self.record.resize(self.size, 0);
                    self.send_record()?;
                }
                Padding::ZstdFrame => {
                    let mut rest = self.size - self.record.len();
                    if rest < 8 {
                        rest += self.size;
                    }
                    write_zstd_padding(&mut self, rest)?;
                }
            }
        }
        Ok(Written {
            file: self.file,
            bytes: self.written,
            verification: self.verification,
        })
    }
}

impl Write for Writer {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.failed {
            return Err(io::Error::other("tape write already failed"));
        }
        let size = data.len().min(self.size - self.record.len());
        self.record.extend_from_slice(&data[..size]);
        if self.record.len() == self.size {
            self.send_record()?;
        }
        Ok(size)
    }

    fn flush(&mut self) -> io::Result<()> {
        // Codec flushes are not tape record boundaries.
        Ok(())
    }
}

pub(super) const DEFAULT_ARCHIVE: &str = match option_env!("XC_DEFAULT_ARCHIVE") {
    Some(path) if !path.is_empty() => path,
    _ => "-",
};

#[derive(Clone, Copy, Debug)]
pub(super) struct DriveSelector<'a> {
    prefix: &'a str,
    letter_suffix: bool,
}

impl<'a> DriveSelector<'a> {
    pub fn from_default(archive: &'a str) -> Option<Self> {
        let (stem, letter_suffix) = match archive.as_bytes().last()? {
            b'l' | b'm' | b'h' => (archive.get(..archive.len() - 1)?, true),
            _ => (archive, false),
        };
        if stem.len() <= 1 || !matches!(stem.as_bytes().last(), Some(b'0'..=b'7')) {
            return None;
        }
        Some(Self {
            prefix: &stem[..stem.len() - 1],
            letter_suffix,
        })
    }

    fn archive(self, unit: u8, density: &OsStr) -> Result<PathBuf> {
        let letter = match density.as_bytes() {
            [letter] => *letter,
            _ => {
                return Err(usage(
                    64,
                    format!(
                        "Malformed density argument: '{}'",
                        density.to_string_lossy()
                    ),
                ));
            }
        };
        let offset = match letter {
            b'l' => 0,
            b'm' => 8,
            b'h' => 16,
            _ => {
                return Err(usage(
                    64,
                    format!("Unknown density: '{}'", char::from(letter)),
                ));
            }
        };
        Ok(if self.letter_suffix {
            format!("{}{unit}{}", self.prefix, char::from(letter))
        } else {
            format!("{}{}", self.prefix, unit + offset)
        }
        .into())
    }
}

pub(super) fn archive(
    selector: Option<DriveSelector<'_>>,
    unit: char,
    density: Option<&OsStr>,
) -> Result<PathBuf> {
    if !matches!(unit, '0'..='7') {
        return Err(usage(
            64,
            format!("-{unit}: (PROGRAM ERROR) Option should have been recognized!?"),
        ));
    }
    let selector =
        selector.ok_or_else(|| usage(64, "Options '-[0-7][lmh]' not supported by *this* tar"))?;
    let density =
        density.ok_or_else(|| usage(64, format!("option requires an argument -- '{unit}'")))?;
    selector.archive(unit as u8 - b'0', density)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Action, Options};
    use std::ffi::OsString;

    #[test]
    fn selectors_follow_the_builds_default_device_suffix() {
        for (default, unit, density, path) in [
            ("/dev/rmt0", '2', "l", "/dev/rmt2"),
            ("/dev/rmt0", '2', "m", "/dev/rmt10"),
            ("/dev/rmt0", '7', "h", "/dev/rmt23"),
            (
                "archive@localhost:/dev/rmt0",
                '1',
                "h",
                "archive@localhost:/dev/rmt17",
            ),
            ("/dev/rmt0l", '2', "l", "/dev/rmt2l"),
            ("/dev/rmt3h", '2', "m", "/dev/rmt2m"),
            ("/dev/rmt7m", '7', "h", "/dev/rmt7h"),
            ("/dev/磁带0", '7', "h", "/dev/磁带23"),
        ] {
            assert_eq!(
                archive(
                    DriveSelector::from_default(default),
                    unit,
                    Some(OsStr::new(density))
                )
                .unwrap(),
                PathBuf::from(path)
            );
        }
        for default in [
            "",
            "-",
            "7",
            "0l",
            "/dev/null",
            "/dev/tape8",
            "/dev/tape4.tar",
        ] {
            assert!(DriveSelector::from_default(default).is_none(), "{default}");
        }
        for (unit, density) in [('0', "lm"), ('1', "v"), ('2', ""), ('8', "l"), ('9', "l")] {
            assert!(
                archive(
                    DriveSelector::from_default("/dev/rmt0"),
                    unit,
                    Some(OsStr::new(density))
                )
                .is_err()
            );
        }
    }

    #[test]
    fn configured_selectors_bind_density_and_select_archives_in_order() {
        let mut options = Options {
            tape_selector: DriveSelector::from_default("archive@localhost:/dev/rmt0"),
            ..Options::default()
        };
        options
            .parse_invocation(
                ["-1m"].map(OsString::from).into(),
                ["tM2f", "h", "named.tar", "-3", "l", "-4m", "entry"]
                    .map(OsString::from)
                    .into(),
            )
            .unwrap();
        assert_eq!(options.action, Some(Action::List));
        assert!(options.volumes.active);
        assert_eq!(
            options.archive.as_deref(),
            Some(std::path::Path::new("archive@localhost:/dev/rmt9"))
        );
        assert_eq!(
            options.archive_tail,
            [
                "archive@localhost:/dev/rmt18",
                "named.tar",
                "archive@localhost:/dev/rmt3",
                "archive@localhost:/dev/rmt12"
            ]
            .map(PathBuf::from)
        );
        assert_eq!(options.members.len(), 1);
        assert_eq!(options.members[0].name, PathBuf::from("entry"));
        assert!(!options.touch, "medium density is not the -m option");
    }
}
