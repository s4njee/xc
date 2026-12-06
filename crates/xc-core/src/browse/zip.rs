//! ZIP's central directory, read without libarchive.
//!
//! The central directory at the end of a ZIP lists every member with its
//! offset, sizes, method and CRC, so an index needs nothing else, and a
//! member can be read by seeking straight to it. Methods this reader cannot
//! decode fall back to libarchive.

use super::store::{Builder, Record, Time, flag, kind};
use crate::error::{Context, Result};
use crate::{Error, ErrorKind};
use std::io::{Read, Seek, SeekFrom};

const END: u32 = 0x0605_4b50;
const END64: u32 = 0x0606_4b50;
const LOCATOR64: u32 = 0x0706_4b50;
const CENTRAL: u32 = 0x0201_4b50;
pub(crate) const LOCAL: u32 = 0x0403_4b50;
/// The end record, without its comment.
const END_LEN: usize = 22;
const MAX_COMMENT: usize = 0xffff;

pub(crate) const STORED: u16 = 0;
pub(crate) const DEFLATE: u16 = 8;
pub(crate) const DEFLATE64: u16 = 9;
pub(crate) const BZIP2: u16 = 12;
pub(crate) const LZMA: u16 = 14;
pub(crate) const ZSTD: u16 = 93;
pub(crate) const XZ: u16 = 95;
pub(crate) const PPMD: u16 = 98;
pub(crate) const AES: u16 = 99;

/// Facts about the whole ZIP.
#[derive(Clone, Debug, Default)]
#[allow(dead_code)] // `prefix` and `disks` are for archive information (BRW-5)
pub(crate) struct Facts {
    pub comment: Vec<u8>,
    /// "version made by" of the first member: the creating system and
    /// the ZIP version of the program.
    pub made_by: Option<u16>,
    /// Bytes before the ZIP proper, such as a self-extractor.
    pub prefix: u64,
    /// The central directory is encrypted (PKWARE strong encryption).
    pub encrypted_directory: bool,
    /// The disk count, for split archives.
    pub disks: u32,
}

struct Cursor<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self
            .at
            .checked_add(n)
            .filter(|&end| end <= self.bytes.len());
        let end = end.ok_or_else(|| Error::corrupt("ZIP central directory record is cut short"))?;
        let bytes = &self.bytes[self.at..end];
        self.at = end;
        Ok(bytes)
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }

    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    fn rest(&self) -> usize {
        self.bytes.len() - self.at
    }
}

fn le16(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn le32(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
}

fn le64(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().unwrap())
}

/// Where the central directory is, from the end records.
struct Directory {
    offset: u64,
    size: u64,
    entries: u64,
    prefix: u64,
    comment: Vec<u8>,
    disks: u32,
}

fn locate<R: Read + Seek>(input: &mut R, length: u64) -> Result<Directory> {
    let tail_len = length.min((END_LEN + MAX_COMMENT + 20) as u64) as usize;
    let tail_start = length - tail_len as u64;
    input.seek(SeekFrom::Start(tail_start))?;
    let mut tail = vec![0; tail_len];
    input
        .read_exact(&mut tail)
        .context("reading the end of the ZIP")?;
    // The end record is the last signature whose comment reaches the end.
    let at = (0..=tail_len.saturating_sub(END_LEN))
        .rev()
        .find(|&at| {
            le32(&tail, at) == END && at + END_LEN + le16(&tail, at + 20) as usize == tail_len
        })
        .or_else(|| {
            // Some writers pad after the comment; take the last signature.
            (0..=tail_len.saturating_sub(END_LEN))
                .rev()
                .find(|&at| le32(&tail, at) == END)
        })
        .ok_or_else(|| {
            Error::new(
                ErrorKind::NotAnArchive,
                "no ZIP end of central directory record",
            )
        })?;
    let end_at = tail_start + at as u64;
    let comment_len = (le16(&tail, at + 20) as usize).min(tail_len - at - END_LEN);
    let comment = tail[at + END_LEN..at + END_LEN + comment_len].to_vec();
    let disk = le16(&tail, at + 4);
    let mut entries = u64::from(le16(&tail, at + 10));
    let mut size = u64::from(le32(&tail, at + 12));
    let mut offset = u64::from(le32(&tail, at + 16));
    let mut disks = u32::from(disk) + 1;
    let mut directory_end = end_at;
    if at >= 20 && le32(&tail, at - 20) == LOCATOR64 {
        let end64 = le64(&tail, at - 20 + 8);
        disks = le32(&tail, at - 20 + 16);
        let mut record = [0; 56];
        input.seek(SeekFrom::Start(end64))?;
        if input.read_exact(&mut record).is_ok() && le32(&record, 0) == END64 {
            entries = le64(&record, 32);
            size = le64(&record, 40);
            offset = le64(&record, 48);
            directory_end = end64;
        } else {
            // A self-extractor's prefix shifts the record too.
            let shifted = (end_at - 20).checked_sub(56);
            let found = match shifted {
                Some(at) => {
                    input.seek(SeekFrom::Start(at))?;
                    input.read_exact(&mut record).is_ok() && le32(&record, 0) == END64
                }
                None => false,
            };
            if !found {
                return Err(Error::corrupt("ZIP64 end of central directory is missing"));
            }
            entries = le64(&record, 32);
            size = le64(&record, 40);
            offset = le64(&record, 48);
            directory_end = shifted.unwrap();
        }
    }
    // A self-extractor or other prefix moves everything by the same
    // amount; the directory still ends where the end records start.
    let actual = directory_end
        .checked_sub(size)
        .ok_or_else(|| Error::corrupt("ZIP central directory size is impossible"))?;
    let prefix = actual
        .checked_sub(offset)
        .ok_or_else(|| Error::corrupt("ZIP central directory offset is past its end"))?;
    Ok(Directory {
        offset: actual,
        size,
        entries,
        prefix,
        comment,
        disks,
    })
}

/// Seconds since 1970 for an MS-DOS date and time, which has no time
/// zone: taken as local time, as libarchive and Info-ZIP do.
fn dos_time(date: u16, time: u16) -> Option<i64> {
    if date == 0 {
        return None;
    }
    // SAFETY: tm is plain data; mktime reads it and the time zone.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = i32::from(date >> 9) + 80;
    tm.tm_mon = i32::from((date >> 5) & 0xf) - 1;
    tm.tm_mday = i32::from(date & 0x1f);
    tm.tm_hour = i32::from(time >> 11);
    tm.tm_min = i32::from((time >> 5) & 0x3f);
    tm.tm_sec = i32::from(time & 0x1f) * 2;
    tm.tm_isdst = -1;
    // SAFETY: tm is initialized above.
    let seconds = unsafe { libc::mktime(&mut tm) };
    (seconds != -1).then_some(seconds as i64)
}

/// 100-nanosecond intervals since 1601 to Unix seconds and nanoseconds.
fn filetime(ticks: u64) -> Option<(i64, u32)> {
    const TO_UNIX: i64 = 11_644_473_600;
    if ticks == 0 {
        return None;
    }
    let seconds = (ticks / 10_000_000) as i64 - TO_UNIX;
    Some((seconds, (ticks % 10_000_000) as u32 * 100))
}

/// What an entry's extra fields add.
#[derive(Default)]
struct Extra {
    size: Option<u64>,
    packed: Option<u64>,
    offset: Option<u64>,
    times: [Option<(i64, u32)>; 4],
    uid: Option<u32>,
    gid: Option<u32>,
    unicode_name: Option<Vec<u8>>,
    unicode_comment: Option<Vec<u8>>,
    aes_method: Option<u16>,
}

fn extras(bytes: &[u8], name: &[u8], comment: &[u8], need: (bool, bool, bool)) -> Result<Extra> {
    let mut extra = Extra::default();
    let mut fields = Cursor::new(bytes);
    while fields.rest() >= 4 {
        let id = fields.u16()?;
        let len = fields.u16()? as usize;
        let Ok(data) = fields.take(len) else {
            // A field cut short at the end: ignore it, as unzip does.
            break;
        };
        let mut field = Cursor::new(data);
        match id {
            // ZIP64: only the values the record left at all ones, in order.
            0x0001 => {
                let (size, packed, offset) = need;
                if size {
                    extra.size = Some(field.u64()?);
                }
                if packed {
                    extra.packed = Some(field.u64()?);
                }
                if offset {
                    extra.offset = Some(field.u64()?);
                }
            }
            // NTFS times.
            0x000a => {
                field.take(4)?;
                while field.rest() >= 4 {
                    let tag = field.u16()?;
                    let size = field.u16()? as usize;
                    if tag == 1 && size >= 24 {
                        let mtime = field.u64()?;
                        let atime = field.u64()?;
                        let ctime = field.u64()?;
                        extra.times[Time::Modified as usize] = filetime(mtime);
                        extra.times[Time::Accessed as usize] = filetime(atime);
                        extra.times[Time::Created as usize] = filetime(ctime);
                        field.take(size - 24)?;
                    } else {
                        field.take(size)?;
                    }
                }
            }
            // Extended timestamp: the central copy has only the mtime.
            0x5455 => {
                let flags = field.u8()?;
                for (bit, slot) in [(0, Time::Modified), (1, Time::Accessed), (2, Time::Created)] {
                    if flags & (1 << bit) != 0 && field.rest() >= 4 {
                        let seconds = field.u32()? as i32;
                        extra.times[slot as usize] = Some((i64::from(seconds), 0));
                    }
                }
            }
            // Info-ZIP Unix, new: variable-size uid and gid.
            0x7875 => {
                field.u8()?;
                let id = |field: &mut Cursor<'_>| -> Result<Option<u32>> {
                    let size = field.u8()? as usize;
                    let bytes = field.take(size)?;
                    Ok((size <= 4).then(|| {
                        bytes
                            .iter()
                            .rev()
                            .fold(0u32, |sum, &b| (sum << 8) | u32::from(b))
                    }))
                };
                extra.uid = id(&mut field)?;
                extra.gid = id(&mut field)?;
            }
            // Info-ZIP Unix, old, and PKWARE Unix: atime, mtime, uid, gid.
            0x5855 | 0x000d => {
                if data.len() >= 8 {
                    let atime = field.u32()?;
                    let mtime = field.u32()?;
                    let times = &mut extra.times;
                    times[Time::Accessed as usize].get_or_insert((i64::from(atime), 0));
                    times[Time::Modified as usize].get_or_insert((i64::from(mtime), 0));
                }
                if data.len() >= 12 {
                    extra.uid.get_or_insert(u32::from(field.u16()?));
                    extra.gid.get_or_insert(u32::from(field.u16()?));
                }
            }
            // Info-ZIP Unicode path and comment: UTF-8, valid while the
            // CRC of the stored name or comment matches.
            0x7075 | 0x6375 => {
                if field.u8()? == 1 {
                    let crc = field.u32()?;
                    let original = if id == 0x7075 { name } else { comment };
                    if crc32fast::hash(original) == crc {
                        let text = field.take(field.rest())?.to_vec();
                        if id == 0x7075 {
                            extra.unicode_name = Some(text);
                        } else {
                            extra.unicode_comment = Some(text);
                        }
                    }
                }
            }
            // WinZip AES: the real method follows.
            0x9901 if data.len() >= 7 => {
                field.take(5)?;
                extra.aes_method = Some(field.u16()?);
            }
            _ => {}
        }
    }
    Ok(extra)
}

/// Read the central directory of the ZIP in `input`, which is `length`
/// bytes long, into `builder`.
pub(crate) fn scan<R: Read + Seek>(
    input: &mut R,
    length: u64,
    builder: &mut Builder,
    mut progress: impl FnMut(u64),
) -> Result<Facts> {
    let directory = locate(input, length)?;
    let mut facts = Facts {
        comment: directory.comment,
        prefix: directory.prefix,
        disks: directory.disks,
        ..Facts::default()
    };
    if directory.disks > 1 {
        return Err(Error::unsupported_format(
            "split ZIP archives (.z01, .zip.001) are not supported",
        ));
    }
    input.seek(SeekFrom::Start(directory.offset))?;
    let mut central = std::io::BufReader::with_capacity(256 * 1024, input.take(directory.size));
    let mut fixed = [0u8; 46];
    let mut variable = Vec::new();
    let mut read = 0u64;
    loop {
        crate::check_interrupt()?;
        match central.read_exact(&mut fixed) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(error) => return Err(error.into()),
        }
        if le32(&fixed, 0) != CENTRAL {
            // An encrypted directory, or the end of a damaged one.
            if builder.store.records.is_empty() && le16(&fixed, 8) & (1 << 13) != 0 {
                facts.encrypted_directory = true;
            }
            break;
        }
        let made_by = le16(&fixed, 4);
        let flags = le16(&fixed, 8);
        let method = le16(&fixed, 10);
        let (time, date) = (le16(&fixed, 12), le16(&fixed, 14));
        let crc = le32(&fixed, 16);
        let packed = u64::from(le32(&fixed, 20));
        let size = u64::from(le32(&fixed, 24));
        let name_len = le16(&fixed, 28) as usize;
        let extra_len = le16(&fixed, 30) as usize;
        let comment_len = le16(&fixed, 32) as usize;
        let attributes = le32(&fixed, 38);
        let offset = u64::from(le32(&fixed, 42));
        variable.resize(name_len + extra_len + comment_len, 0);
        central
            .read_exact(&mut variable)
            .map_err(|_| Error::truncated("ZIP central directory is cut short"))?;
        read += (46 + variable.len()) as u64;
        progress(read);
        let name = &variable[..name_len];
        let comment = &variable[name_len + extra_len..];
        let extra = extras(
            &variable[name_len..name_len + extra_len],
            name,
            comment,
            (
                size == 0xffff_ffff,
                packed == 0xffff_ffff,
                offset == 0xffff_ffff,
            ),
        )?;
        facts.made_by.get_or_insert(made_by);

        let unix = made_by >> 8 == 3 || made_by >> 8 == 19;
        let mode = unix.then_some(attributes >> 16).filter(|&mode| mode != 0);
        let file_type = mode.map(|mode| mode & libc::S_IFMT);
        let kind = if file_type == Some(libc::S_IFLNK) {
            kind::SYMLINK
        } else if name.ends_with(b"/")
            || file_type == Some(libc::S_IFDIR)
            || (file_type.is_none() && attributes & 0x10 != 0)
        {
            kind::DIRECTORY
        } else if file_type.is_none_or(|kind| kind == libc::S_IFREG) {
            kind::FILE
        } else {
            kind::OTHER
        };
        let utf8 = flags & (1 << 11) != 0;
        let stored_name = match &extra.unicode_name {
            Some(unicode) if !utf8 => unicode.as_slice(),
            _ => name,
        };
        // Directory names keep no trailing slash in the index.
        let mut record = builder.record(super::scan::trim_slash(stored_name), kind)?;
        if utf8 || extra.unicode_name.is_some() {
            record.flags |= flag::UTF8;
        }
        let real_method = if method == AES {
            extra.aes_method.unwrap_or(method)
        } else {
            method
        };
        record.method = real_method;
        record.size = extra.size.unwrap_or(size);
        record.packed = extra.packed.unwrap_or(packed);
        record.flags |= flag::PACKED | flag::SIZE;
        // AES-2 leaves the CRC out; it authenticates instead.
        if !(method == AES && crc == 0) {
            record.crc = crc;
            record.flags |= flag::CRC;
        }
        record.header = extra
            .offset
            .unwrap_or(offset)
            .checked_add(directory.prefix)
            .context("ZIP member offset overflow")?;
        if flags & 1 != 0 || method == AES {
            record.flags |= flag::ENCRYPTED;
        }
        if real_method == STORED && record.flags & flag::ENCRYPTED == 0 {
            record.flags |= flag::DIRECT;
        }
        if let Some(mode) = mode {
            record.mode = mode & 0o7777;
            record.flags |= flag::MODE;
        }
        if let Some(uid) = extra.uid {
            record.uid = uid;
            record.flags |= flag::UID;
        }
        if let Some(gid) = extra.gid {
            record.gid = gid;
            record.flags |= flag::GID;
        }
        for (slot, time) in extra.times.iter().enumerate() {
            if let Some((seconds, nanos)) = time {
                let which = [Time::Modified, Time::Accessed, Time::Changed, Time::Created][slot];
                record.set_time(which, *seconds, *nanos);
            }
        }
        if record.time(Time::Modified).is_none() {
            if let Some(seconds) = dos_time(date, time) {
                record.set_time(Time::Modified, seconds, 0);
            }
        }
        let comment = extra.unicode_comment.as_deref().unwrap_or(comment);
        builder.comment(&mut record, comment);
        builder.push(record)?;
    }
    if !facts.encrypted_directory && builder.store.records.len() as u64 != directory.entries {
        // Archives with more than 65,535 entries and no ZIP64 record wrap
        // the count; trust the directory itself then.
        if directory.entries != builder.store.records.len() as u64 & 0xffff {
            return Err(Error::corrupt(format!(
                "ZIP central directory lists {} entries, but its end record says {}",
                builder.store.records.len(),
                directory.entries
            )));
        }
    }
    Ok(facts)
}

/// Read past the local header that `input` starts at, so that it is at
/// the member's data, and return the header's length.
pub(crate) fn skip_local_header(input: &mut impl Read) -> Result<u64> {
    let mut local = [0u8; 30];
    input
        .read_exact(&mut local)
        .map_err(|_| Error::truncated("ZIP local header is cut short"))?;
    if le32(&local, 0) != LOCAL {
        return Err(Error::corrupt("ZIP local header signature is wrong"));
    }
    let rest = u64::from(le16(&local, 26)) + u64::from(le16(&local, 28));
    if std::io::copy(&mut input.take(rest), &mut std::io::sink())? != rest {
        return Err(Error::truncated("ZIP local header is cut short"));
    }
    Ok(30 + rest)
}

/// The name of the program and system that made the ZIP, from "version
/// made by".
pub(crate) fn creator(made_by: u16) -> String {
    let system = match made_by >> 8 {
        0 => "MS-DOS or Windows",
        1 => "Amiga",
        2 => "OpenVMS",
        3 => "Unix",
        4 => "VM/CMS",
        5 => "Atari ST",
        6 => "OS/2 HPFS",
        7 => "Macintosh",
        8 => "Z-System",
        9 => "CP/M",
        10 => "Windows NTFS",
        11 => "MVS",
        12 => "VSE",
        13 => "Acorn RISC OS",
        14 => "VFAT",
        15 => "alternate MVS",
        16 => "BeOS",
        17 => "Tandem",
        18 => "OS/400",
        19 => "macOS",
        _ => "an unknown system",
    };
    let version = made_by & 0xff;
    format!("{system}, ZIP {}.{}", version / 10, version % 10)
}

/// A reader of a member's uncompressed bytes, from `input` positioned at
/// its data. None when this reader cannot decode the method.
pub(crate) fn decoder<'a>(
    input: Box<dyn Read + Send + 'a>,
    record: &Record,
) -> Result<Option<Box<dyn Read + Send + 'a>>> {
    if record.has(flag::ENCRYPTED) {
        return Err(Error::new(
            ErrorKind::PasswordRequired,
            "this member is encrypted; reading encrypted members is not supported yet",
        ));
    }
    let raw = input.take(record.packed);
    Ok(Some(match record.method {
        STORED => Box::new(raw),
        DEFLATE => Box::new(flate2::read::DeflateDecoder::new(raw)),
        BZIP2 => Box::new(bzip2::read::BzDecoder::new(raw)),
        ZSTD => Box::new(zstd::stream::read::Decoder::new(raw)?),
        XZ => Box::new(xz2::read::XzDecoder::new(raw)),
        LZMA => {
            // ZIP's LZMA header: version (2), properties length (2),
            // properties. liblzma's "alone" format wants the properties and
            // the uncompressed size.
            let mut raw = raw;
            let mut header = [0u8; 4];
            raw.read_exact(&mut header)
                .map_err(|_| Error::truncated("ZIP LZMA header is cut short"))?;
            let properties_len = le16(&header, 2) as usize;
            if properties_len != 5 {
                return Err(Error::corrupt("ZIP LZMA properties have the wrong length"));
            }
            let mut alone = vec![0u8; 13];
            raw.read_exact(&mut alone[..5])
                .map_err(|_| Error::truncated("ZIP LZMA header is cut short"))?;
            alone[5..].copy_from_slice(&record.size.to_le_bytes());
            let stream = xz2::stream::Stream::new_lzma_decoder(u64::MAX)
                .map_err(|error| Error::corrupt(format!("LZMA: {error}")))?;
            Box::new(xz2::read::XzDecoder::new_stream(
                std::io::Cursor::new(alone).chain(raw),
                stream,
            ))
        }
        _ => return Ok(None),
    }))
}

/// Checks a member's size and CRC as it is read, so that a damaged or
/// lying archive fails instead of yielding wrong or endless bytes.
pub(crate) struct Checked<R> {
    inner: R,
    expected_size: u64,
    expected_crc: Option<u32>,
    read: u64,
    crc: crc32fast::Hasher,
    /// Whether every byte so far went through `crc`: not after a seek.
    whole: bool,
}

impl<R> Checked<R> {
    pub fn new(inner: R, record: &Record) -> Self {
        Self {
            inner,
            expected_size: record.size,
            expected_crc: record.has(flag::CRC).then_some(record.crc),
            read: 0,
            crc: crc32fast::Hasher::new(),
            whole: true,
        }
    }

    /// Where the next read starts, from the member's start.
    pub fn position(&self) -> u64 {
        self.read
    }

    /// The member's size.
    pub fn size(&self) -> u64 {
        self.expected_size
    }
}

impl<R: std::io::Seek> Checked<R> {
    /// Continue at `position`, which counts from the member's start. The
    /// CRC-32 is checked again only after a seek back to the start.
    pub fn seek_to(&mut self, position: u64) -> std::io::Result<u64> {
        self.inner.seek(std::io::SeekFrom::Start(position))?;
        self.read = position;
        self.crc = crc32fast::Hasher::new();
        self.whole = position == 0;
        Ok(position)
    }
}

impl<R: Read> Read for Checked<R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        crate::check_interrupt()?;
        if buf.is_empty() || self.read > self.expected_size {
            // Past the end, after a seek there.
            return Ok(0);
        }
        // Ask for one byte past the end, to notice a member that is longer
        // than its directory entry says.
        let room = (self.expected_size - self.read).saturating_add(1);
        let limit = (buf.len() as u64).min(room) as usize;
        let n = self.inner.read(&mut buf[..limit])?;
        if self.read + n as u64 > self.expected_size {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "the member is longer than the archive says",
            ));
        }
        self.crc.update(&buf[..n]);
        self.read += n as u64;
        if n == 0 {
            if self.read != self.expected_size {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "the member is shorter than the archive says",
                ));
            }
            if let Some(expected) = self.expected_crc.filter(|_| self.whole) {
                if self.crc.clone().finalize() != expected {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::InvalidData,
                        "the member's CRC-32 does not match",
                    ));
                }
            }
        }
        Ok(n)
    }
}
