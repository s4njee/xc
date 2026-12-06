//! Streaming tar reader. PAX record lengths, not newlines, delimit metadata.
use super::{PaxOptions, ReadOptions, Style, input::Input, volume, wire};
use crate::entry::{Entry, EntryContent, Kind};
use crate::error::{Context, Result, bail, ensure, require};
use crate::{Error, ErrorKind};
use filetime::FileTime;
use std::ffi::OsStr;
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom, Take, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use tar::{EntryType, GnuExtSparseHeader, GnuSparseHeader, Header};

const BLOCK: u64 = 512;
pub(super) const MAX_EXTENSION: u64 = 16 * 1024 * 1024;
const MAX_EXTENTS: usize = 1_000_000;

#[derive(Clone, Debug, Default)]
pub struct Pax(Vec<(Vec<u8>, Vec<u8>)>);

impl Pax {
    pub(super) fn from_fields(fields: super::metadata::Fields) -> Self {
        Self(fields)
    }

    pub(super) fn extend_fields(&mut self, fields: super::metadata::Fields) {
        self.0.extend(fields);
    }

    pub fn records(&self) -> impl DoubleEndedIterator<Item = (&[u8], &[u8])> + '_ {
        self.0
            .iter()
            .map(|(key, value)| (key.as_slice(), value.as_slice()))
    }

    pub fn get(&self, key: &[u8]) -> Option<&[u8]> {
        self.records()
            .rev()
            .find_map(|(k, value)| (k == key).then_some(value))
    }

    pub(super) fn from_bytes(mut data: &[u8]) -> Result<Self> {
        let mut records = Vec::new();
        while !data.is_empty() {
            let space = data
                .iter()
                .position(|&b| b == b' ')
                .context("missing PAX record length")?;
            let length = decimal(&data[..space]).context("invalid PAX record length")?;
            let length = usize::try_from(length)?;
            ensure!(
                length > space + 2 && length <= data.len(),
                "PAX record length exceeds its header"
            );
            let (record, tail) = data.split_at(length);
            ensure!(
                record.last() == Some(&b'\n'),
                "missing PAX record terminator"
            );
            let kv = &record[space + 1..length - 1];
            let equals = kv
                .iter()
                .position(|&b| b == b'=')
                .context("missing PAX key separator")?;
            require!(
                equals != 0 && !kv[..equals].contains(&0),
                ErrorKind::Corrupt {
                    entry: None,
                    offset: None
                },
                "invalid PAX key"
            );
            records.push((kv[..equals].to_vec(), kv[equals + 1..].to_vec()));
            data = tail;
        }
        Ok(Self(records))
    }

    fn merge_globals(&mut self, mut update: Self) {
        for (key, value) in update.0.drain(..) {
            self.0.retain(|(existing, _)| existing != &key);
            if !value.is_empty() {
                self.0.push((key, value));
            }
        }
    }

    pub(super) fn member_path(&self) -> Option<&[u8]> {
        self.get(b"GNU.sparse.name").or_else(|| self.get(b"path"))
    }

    pub(crate) fn for_gnu_label(&self) -> Self {
        Self(self.0.iter().rev().cloned().collect())
    }
}

pub(super) fn decimal(bytes: &[u8]) -> Result<u64> {
    ensure!(
        !bytes.is_empty() && bytes.iter().all(u8::is_ascii_digit),
        "expected decimal number"
    );
    Ok(std::str::from_utf8(bytes)?.parse()?)
}

fn padded_remaining(size: u64) -> usize {
    ((BLOCK - size % BLOCK) % BLOCK) as usize
}

fn pad(input: &mut dyn Read, size: u64) -> io::Result<()> {
    let mut padding = [0u8; BLOCK as usize];
    input.read_exact(&mut padding[..padded_remaining(size)])
}

pub(super) fn exact_or_eof(input: &mut dyn Read, block: &mut [u8]) -> io::Result<bool> {
    let first = loop {
        match input.read(&mut block[..1]) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => break result?,
        }
    };
    if first == 0 {
        return Ok(false);
    }
    input.read_exact(&mut block[1..])?;
    Ok(true)
}

pub(super) fn extension(input: &mut dyn Read, size: u64) -> Result<Vec<u8>> {
    let data = metadata_body(input, size)?;
    pad(input, size)?;
    Ok(data)
}

fn tracked_extension(
    input: &mut dyn Read,
    size: u64,
    tracking: Option<&super::volume::Tracking>,
) -> Result<Vec<u8>> {
    if let Some(state) = tracking {
        state.reading_extension(true);
    }
    let result = extension(input, size);
    if let Some(state) = tracking {
        state.reading_extension(false);
    }
    result
}

fn metadata_body(input: &mut dyn Read, size: u64) -> Result<Vec<u8>> {
    ensure!(size <= MAX_EXTENSION, "tar metadata header exceeds 16 MiB");
    let mut data = vec![0; size as usize];
    input.read_exact(&mut data)?;
    Ok(data)
}

/// An error reading the first header: input that does not even start like a
/// tar archive is not one; a damaged tar header is still corrupt.
fn first_header_error(header: &Header, error: Error) -> Error {
    let tar_magic = header.as_bytes()[257..262] == *b"ustar";
    if tar_magic
        || !matches!(
            error.kind(),
            ErrorKind::Corrupt { .. } | ErrorKind::Truncated
        )
    {
        error
    } else {
        error.with_kind(ErrorKind::NotAnArchive)
    }
}

/// A header field the `tar` crate could not parse: the header is damaged.
pub(super) fn corrupt_field(error: io::Error) -> Error {
    Error::from(error).with_kind(ErrorKind::Corrupt {
        entry: None,
        offset: None,
    })
}

pub(super) fn header_checksum(header: &Header) -> Result<()> {
    let data = header.as_bytes();
    let fields = || data[..148].iter().chain(&data[156..]);
    let signed = fields().map(|byte| i64::from(*byte as i8)).sum::<i64>() + 8 * 32;
    let unsigned = fields().map(|byte| u64::from(*byte)).sum::<u64>() + 8 * 32;
    let expected = u64::from(header.cksum().map_err(corrupt_field)?);
    if expected == unsigned || signed >= 0 && expected == signed as u64 {
        Ok(())
    } else {
        Err(Error::corrupt("archive header checksum mismatch"))
    }
}

pub(super) fn visit_metadata(
    input: impl super::input::Input,
    settings: ReadOptions<'_>,
    before_drain: impl FnOnce(),
    mut visitor: impl FnMut(&Entry, &Header, &Pax, &mut Payload<'_>) -> Result<()>,
) -> Result<()> {
    let drain = input.drain_after_read();
    walk(
        input,
        settings,
        true,
        drain,
        before_drain,
        |input, remaining| {
            let skipped = input.inner.skip_records(input.position, remaining)?;
            input.position = input
                .position
                .checked_add(skipped)
                .context("archive offset overflow")?;
            let rest = remaining
                .checked_sub(skipped)
                .context("seek exceeded member size")?;
            let copied = crate::copy(&mut input.take(rest), &mut io::sink())?;
            if copied != rest {
                return Err(Error::truncated("truncated tar member"));
            }
            Ok(())
        },
        |entry, header, pax, data, _| visitor(entry, header, pax, data),
    )
}

pub struct IndexedMember {
    pub name: PathBuf,
    pub update_cutoff: FileTime,
    pub start: u64,
    pub end: u64,
    pub stored_size: u64,
    pub sparse: Option<volume::SparseRange>,
    pub label: Option<super::volume::Label>,
    pub global: bool,
    pub style: Style,
    pub legacy_blocks: u64,
}

#[derive(Clone, Copy)]
pub enum ReadEvent<'a> {
    Zero(u64),
    Eof(u64),
    LoneZero(u64),
    UnknownKeyword(&'a [u8]),
    Unrecognized,
    Skip(u64),
}

struct RecordSpan {
    start: u64,
    end: u64,
    /// Where the member's stored data starts.
    data: u64,
    stored_size: u64,
    sparse: Option<volume::SparseRange>,
    style: Style,
    extended: bool,
}

pub struct FilterMember<'a> {
    pub name: &'a Path,
    pub first: bool,
    pub global: bool,
}

pub fn filter_records(
    input: impl super::input::Input,
    output: &mut dyn Write,
    record_size: usize,
    settings: ReadOptions<'_>,
    io: wire::FilterIo<'_>,
    mut choose: impl FnMut(FilterMember<'_>) -> Result<bool>,
) -> Result<bool> {
    let tape = std::cell::RefCell::new(wire::Tape::new(output, record_size, io));
    let event = |event: ReadEvent<'_>| -> Result<()> {
        if settings.ignore_zeros {
            match event {
                ReadEvent::Zero(_) => tape.borrow_mut().ignored_zero()?,
                ReadEvent::Eof(_) => tape.borrow().end_of_input()?,
                _ => {}
            }
        }
        if let Some(report) = settings.events {
            report(event)?;
        }
        Ok(())
    };
    let first_label_guard = settings.guard_label;
    walk(
        wire::Capture { input, tape: &tape },
        ReadOptions {
            events: Some(&event),
            ..settings
        },
        false,
        false,
        || {},
        |input, remaining| {
            let skipped = input.inner.skip_records(input.position, remaining)?;
            input.position = input
                .position
                .checked_add(skipped)
                .context("archive offset overflow")?;
            let rest = remaining
                .checked_sub(skipped)
                .context("invalid record skip")?;
            let copied = crate::copy(&mut input.take(rest), &mut io::sink())?;
            if copied != rest {
                return Err(Error::truncated("truncated tar member"));
            }
            Ok(())
        },
        |entry, header, pax, _, span| {
            let global = header.entry_type() == EntryType::XGlobalHeader
                || header.entry_type().as_byte() == b'V' && header.as_ustar().is_some();
            let first = span.start == 0;
            let label = volume::Label::decode(header, global.then_some(pax))?;
            let guarded = global && first && first_label_guard && label.is_some();
            let keep = choose(FilterMember {
                name: &entry.path,
                first,
                global,
            })?;
            tape.borrow_mut()
                .member(span.start, span.end, keep, span.extended && !guarded)
        },
    )?;
    tape.into_inner().finish()
}

/// Where one member sits in an uncompressed tar stream, for the archive
/// index (`crate::browse`).
pub(crate) struct MemberSpan {
    /// The first byte of the member's first header, extensions included.
    pub start: u64,
    /// The first byte of its stored data.
    pub data: u64,
    /// Whether its stored data is a sparse layout rather than its contents.
    pub sparse: bool,
}

/// Moves a reader to an absolute position.
pub(crate) type SeekTo<'a, R> = &'a dyn Fn(&mut R, u64) -> io::Result<()>;

/// Visit every member of the tar stream `input`, with its span. `seek`
/// skips a member's data without reading it; without one, the data is
/// read and dropped.
pub(crate) fn scan_members<R: Read>(
    input: R,
    seek: Option<SeekTo<'_, R>>,
    mut visit: impl FnMut(&Entry, &Header, &Pax, MemberSpan) -> Result<()>,
) -> Result<()> {
    walk(
        input,
        ReadOptions::default(),
        false,
        false,
        || {},
        |input, remaining| {
            let end = input
                .position
                .checked_add(remaining)
                .context("archive offset overflow")?;
            if let Some(seek) = seek {
                seek(&mut input.inner, end)?;
                input.position = end;
                return Ok(());
            }
            ensure!(
                crate::copy(&mut input.take(remaining), &mut io::sink())? == remaining,
                "truncated tar member"
            );
            Ok(())
        },
        |entry, header, pax, data, span| {
            visit(
                entry,
                header,
                pax,
                MemberSpan {
                    start: span.start,
                    data: span.data,
                    sparse: data.is_sparse(),
                },
            )
        },
    )
}

/// Read the one member whose headers start at the beginning of `input`,
/// handing its logical contents to `read`.
#[allow(dead_code)] // for reading members (BRW-2)
pub(crate) fn read_member(
    input: impl Read,
    read: impl FnOnce(&Entry, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    let stop = std::cell::Cell::new(false);
    let mut read = Some(read);
    walk(
        input,
        ReadOptions {
            stop: Some(&stop),
            ..ReadOptions::default()
        },
        false,
        false,
        || {},
        |input, remaining| {
            crate::copy(&mut input.take(remaining), &mut io::sink())?;
            Ok(())
        },
        |entry, _, _, data, _| {
            stop.set(true);
            match read.take() {
                Some(read) => read(entry, data),
                None => Ok(()),
            }
        },
    )
}

pub fn index_file<R: Read + Seek>(
    file: &mut BufReader<R>,
    length: u64,
    pax_options: &PaxOptions,
    guard_label: bool,
    ignore_zeros: bool,
) -> Result<Vec<IndexedMember>> {
    let mut records = Vec::new();
    walk(
        file,
        ReadOptions {
            pax: Some(pax_options),
            guard_label,
            ignore_zeros,
            ..ReadOptions::default()
        },
        false,
        false,
        || {},
        |input, remaining| {
            let end = input
                .position
                .checked_add(remaining)
                .context("archive offset overflow")?;
            if end > length {
                return Err(Error::truncated("truncated tar member"));
            }
            input.inner.seek(SeekFrom::Start(end))?;
            input.position = end;
            Ok(())
        },
        |entry, header, pax, data, span| {
            ensure!(span.end <= length, "truncated tar member");
            records.push(index_member(entry, header, pax, data, span)?);
            Ok(())
        },
    )?;
    Ok(records)
}

// Record-oriented index reader. Stop at the first end marker, as GNU's
// append scan does. The mutation caller checks the second marker and tail
// separately without reporting those validation reads as checkpoints.
pub fn index_records(
    input: impl super::input::Input,
    pax: &PaxOptions,
    guard_label: bool,
    mut member: impl FnMut(&IndexedMember),
) -> Result<Vec<IndexedMember>> {
    let mut records = Vec::new();
    walk(
        input,
        ReadOptions {
            pax: Some(pax),
            guard_label,
            ..ReadOptions::default()
        },
        false,
        false,
        || {},
        |input, remaining| {
            let skipped = input.inner.skip_records(input.position, remaining)?;
            input.position = input
                .position
                .checked_add(skipped)
                .context("archive offset overflow")?;
            let rest = remaining
                .checked_sub(skipped)
                .context("invalid record skip")?;
            ensure!(
                crate::copy(&mut input.take(rest), &mut io::sink())? == rest,
                "truncated tar member"
            );
            Ok(())
        },
        |entry, header, pax, data, span| {
            let indexed = index_member(entry, header, pax, data, span)?;
            member(&indexed);
            records.push(indexed);
            Ok(())
        },
    )?;
    Ok(records)
}

// Index a sequential archive without reading past its second end marker.
// A tape client needs the drive to remain at the physical record that
// contains the marker, not at the next filemark.
pub fn index_stream(
    input: impl Read,
    pax_options: &PaxOptions,
    guard_label: bool,
    member: impl FnMut(&IndexedMember),
    end_marker: impl Fn(),
) -> Result<(Vec<IndexedMember>, u64)> {
    index_stream_with(input, pax_options, guard_label, None, member, end_marker)
}

// GNU's update scan stops at the first end marker, even if the second marker
// falls on the next volume. Keep the transport positioned on the first one.
pub fn index_volumes(
    input: impl Read,
    pax_options: &PaxOptions,
    guard_label: bool,
    tracking: &volume::Tracking,
    member: impl FnMut(&IndexedMember),
) -> Result<(Vec<IndexedMember>, u64)> {
    index_stream_with(
        input,
        pax_options,
        guard_label,
        Some(tracking),
        member,
        || {},
    )
}

fn index_stream_with(
    input: impl Read,
    pax_options: &PaxOptions,
    guard_label: bool,
    tracking: Option<&volume::Tracking>,
    mut member: impl FnMut(&IndexedMember),
    end_marker: impl Fn(),
) -> Result<(Vec<IndexedMember>, u64)> {
    use std::cell::Cell;

    let end = Cell::new(None);
    let event = |event: ReadEvent<'_>| -> Result<()> {
        match event {
            ReadEvent::Zero(block) => {
                end.set(Some(
                    block
                        .checked_mul(BLOCK)
                        .context("archive offset overflow")?,
                ));
                end_marker();
            }
            ReadEvent::Eof(_) | ReadEvent::LoneZero(_) => {
                bail!("archive is missing end-of-archive blocks")
            }
            _ => {}
        }
        Ok(())
    };
    let mut records = Vec::new();
    walk(
        input,
        ReadOptions {
            pax: Some(pax_options),
            guard_label,
            events: Some(&event),
            first_end_block: tracking.is_some(),
            tracking,
            ..ReadOptions::default()
        },
        false,
        false,
        || {},
        |input, remaining| {
            ensure!(
                crate::copy(&mut input.take(remaining), &mut io::sink())? == remaining,
                "truncated tar member"
            );
            Ok(())
        },
        |entry, header, pax, data, span| {
            let indexed = index_member(entry, header, pax, data, span)?;
            member(&indexed);
            records.push(indexed);
            Ok(())
        },
    )?;
    Ok((
        records,
        end.get()
            .context("archive is missing end-of-archive blocks")?,
    ))
}

fn index_member(
    entry: &Entry,
    header: &Header,
    pax: &Pax,
    data: &Payload<'_>,
    span: RecordSpan,
) -> Result<IndexedMember> {
    let global = header.entry_type() == EntryType::XGlobalHeader
        || header.entry_type().as_byte() == b'V' && header.as_ustar().is_some();
    let mtime = entry.mtime.unwrap_or_else(FileTime::zero);
    // A legacy header has no subsecond precision. GNU compares it at
    // whole-second resolution but uses the full PAX timestamp when present.
    let update_cutoff = if pax.get(b"mtime").is_some() {
        mtime
    } else {
        FileTime::from_unix_time(mtime.unix_seconds(), 999_999_999)
    };
    Ok(IndexedMember {
        name: entry.path.clone(),
        update_cutoff,
        start: span.start,
        end: span.end,
        stored_size: span.stored_size,
        sparse: span.sparse,
        label: volume::Label::decode(header, global.then_some(pax))?,
        global,
        style: span.style,
        legacy_blocks: data.legacy_blocks,
    })
}

struct Tracked<T> {
    inner: T,
    position: u64,
}

impl<T: Read> Read for Tracked<T> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.position = self
            .position
            .checked_add(n as u64)
            .ok_or_else(|| io::Error::other("archive offset overflow"))?;
        Ok(n)
    }
}

fn walk<T: Read>(
    input: T,
    settings: ReadOptions<'_>,
    streaming: bool,
    drain: bool,
    before_drain: impl FnOnce(),
    mut skip: impl FnMut(&mut Tracked<T>, u64) -> Result<()>,
    mut visitor: impl FnMut(&Entry, &Header, &Pax, &mut Payload<'_>, RecordSpan) -> Result<()>,
) -> Result<()> {
    let ReadOptions {
        ignore_zeros,
        first_end_block,
        guard_label,
        tracking,
        pax: cli_pax,
        events,
        recover_headers,
        stop,
    } = settings;
    let mut input = Tracked {
        inner: input,
        position: 0,
    };
    let mut start = 0;
    let mut global = Pax::default();
    let mut local = None;
    let mut long_name = None;
    let mut long_link = None;
    let mut legacy_blocks = 0u64;
    let mut first_block = true;
    let mut skipping_bad_headers = false;
    let mut header = Header::new_old();
    let block_at = |position: u64| {
        position.saturating_add(tracking.map_or(0, volume::Tracking::hidden_bytes)) / BLOCK
    };
    loop {
        crate::check_interrupt()?;
        let read = exact_or_eof(&mut input, header.as_mut_bytes());
        // Only the input ending early, not an error from a decoder below.
        let read = match read {
            Err(error) if first_block && error.get_ref().is_none() => {
                return Err(first_header_error(&header, error.into()));
            }
            read => read?,
        };
        if !read {
            if let Some(report) = events {
                report(ReadEvent::Eof(block_at(input.position)))?;
            }
            break;
        }
        if let Some(mut update) = tracking.and_then(volume::Tracking::take_globals) {
            update.0.reverse();
            global = update;
        }
        if header.as_bytes().iter().all(|&b| b == 0) {
            if let Some(report) = events {
                report(ReadEvent::Zero(block_at(input.position) - 1))?;
            }
            if first_end_block {
                break;
            }
            first_block = false;
            skipping_bad_headers = false;
            if ignore_zeros {
                if let Some(tracking) = tracking {
                    tracking.begin_end();
                }
                start = input.position;
                continue;
            } else {
                if let Some(tracking) = tracking {
                    tracking.begin_end();
                    let mut second = [0; 512];
                    ensure!(
                        exact_or_eof(&mut input, &mut second)? && second.iter().all(|&b| b == 0),
                        "missing second end-of-archive block"
                    );
                } else if let Some(report) = events {
                    let second_block = block_at(input.position);
                    let mut second = [0; 512];
                    let found = exact_or_eof(&mut input, &mut second)?;
                    if !found || second.iter().any(|&byte| byte != 0) {
                        report(ReadEvent::LoneZero(second_block))?;
                    }
                }
                break;
            }
        }
        if let Err(error) = header_checksum(&header) {
            let Some(report) = events.filter(|_| recover_headers) else {
                if first_block {
                    return Err(first_header_error(&header, error));
                }
                return Err(error);
            };
            if first_block {
                report(ReadEvent::Unrecognized)?;
            }
            if !skipping_bad_headers {
                report(ReadEvent::Skip(
                    block_at(input.position).saturating_sub(legacy_blocks),
                ))?;
            }
            first_block = false;
            skipping_bad_headers = true;
            start = input.position;
            local = None;
            long_name = None;
            long_link = None;
            legacy_blocks = 0;
            continue;
        }
        first_block = false;
        skipping_bad_headers = false;
        let header_block = block_at(input.position) - 1;
        let ty = header.entry_type();
        if let Some(tracking) = tracking {
            tracking.resume_after_end();
        }
        ensure!(
            ty.as_byte() != b'M' || tracking.is_none_or(|state| !state.initial_volume()),
            "archive starts with a continuation; supply the first volume"
        );
        ensure!(
            streaming || ty.as_byte() != b'M',
            "cannot modify a multi-volume continuation"
        );
        // Old GNU label blocks only initialize the name, type, and mtime.
        let label = ty.as_byte() == b'V';
        let header_size = if label {
            0
        } else {
            header.entry_size().map_err(corrupt_field)?
        };
        match ty {
            EntryType::XGlobalHeader => {
                let mut update =
                    Pax::from_bytes(&tracked_extension(&mut input, header_size, tracking)?)?;
                ensure!(
                    streaming
                        || !update.records().any(|(key, _)| {
                            matches!(
                                key,
                                b"GNU.volume.filename" | b"GNU.volume.size" | b"GNU.volume.offset"
                            )
                        }),
                    "cannot modify a multi-volume continuation"
                );
                let label = (start == 0)
                    .then(|| update.get(b"GNU.volume.label"))
                    .flatten();
                let guarded = guard_label && label.is_some();
                if !streaming || label.is_some() {
                    // Index global headers as independent records. They must
                    // not be included in the following member's byte range.
                    ensure!(
                        local.is_none() && long_name.is_none() && long_link.is_none(),
                        "global PAX header interrupts a member's extensions"
                    );
                    let entry = Entry {
                        path: PathBuf::from(OsStr::from_bytes(label.unwrap_or_default())),
                        kind: Kind::Unsupported,
                        size: 0,
                        mode: 0,
                        mtime: if guarded {
                            Some(FileTime::from_unix_time(0, 0))
                        } else {
                            header_timestamp(&header).ok()
                        },
                    };
                    let mut label_header = header.clone();
                    if label.is_some() {
                        label_header.set_entry_type(EntryType::new(b'V'));
                    }
                    label_header.set_uid(0);
                    label_header.set_gid(0);
                    let mut empty = io::empty();
                    let mut payload = Payload {
                        raw: (&mut empty as &mut dyn Read).take(0),
                        sparse: None,
                        logical_read: 0,
                        extent: 0,
                        header_block: 0,
                        legacy_blocks: 0,
                    };
                    let label_fields;
                    let fields = if !streaming {
                        &update
                    } else {
                        label_fields = if guarded {
                            Pax::default()
                        } else {
                            update.for_gnu_label()
                        };
                        &label_fields
                    };
                    visitor(
                        &entry,
                        &label_header,
                        fields,
                        &mut payload,
                        RecordSpan {
                            start,
                            end: input.position,
                            data: input.position,
                            stored_size: 0,
                            sparse: None,
                            style: Style::Pax,
                            extended: true,
                        },
                    )?;
                    start = input.position;
                }
                if guarded {
                    // GNU consumes the first global header to check -V. Its
                    // ordinary fields don't enter the member defaults.
                    global = Pax::default();
                } else if cli_pax.is_some() {
                    // GNU replaces the previous global list, and decodes
                    // records in reverse (the first duplicate wins).
                    update.0.reverse();
                    global = update;
                } else {
                    global.merge_globals(update);
                }
                continue;
            }
            EntryType::XHeader => {
                ensure!(local.is_none(), "multiple PAX headers for one tar member");
                local = Some(Pax::from_bytes(&tracked_extension(
                    &mut input,
                    header_size,
                    tracking,
                )?)?);
                continue;
            }
            EntryType::GNULongName | EntryType::GNULongLink => {
                let slot = if ty == EntryType::GNULongName {
                    &mut long_name
                } else {
                    &mut long_link
                };
                ensure!(
                    slot.is_none(),
                    "multiple GNU long fields for one tar member"
                );
                let mut value = tracked_extension(&mut input, header_size, tracking)?;
                legacy_blocks += 1 + header_size.div_ceil(BLOCK);
                if value.last() == Some(&0) {
                    value.pop();
                }
                *slot = Some(value);
                continue;
            }
            _ => {}
        }
        let record_style = if header.as_ustar().is_some() {
            if local.is_some() {
                Style::Pax
            } else {
                Style::Ustar
            }
        } else if header.as_gnu().is_some() {
            Style::Gnu
        } else {
            Style::V7
        };
        let extended = local.is_some() || legacy_blocks != 0;
        let mut local = local.take().unwrap_or_default();
        if let Some(report) = events {
            for (key, _) in local.records() {
                if cli_pax.is_none_or(|policy| policy.keep_local(key)) && !known_keyword(key) {
                    report(ReadEvent::UnknownKeyword(key))?;
                }
            }
        }
        let local_name = long_name.take();
        let local_link = long_link.take();
        let wire_path = tracking
            .map(|_| {
                local
                    .member_path()
                    .or_else(|| global.member_path())
                    .or(local_name.as_deref())
                    .map_or_else(
                        || header.path().map(|name| name.into_owned()),
                        |name| Ok(PathBuf::from(OsStr::from_bytes(name))),
                    )
            })
            .transpose()?;
        let mut pax = if let Some(policy) = cli_pax.filter(|_| !label) {
            let mut fields = policy.read_overrides(false).cloned().collect::<Vec<_>>();
            fields.extend(global.0.iter().cloned());
            local.0.retain(|(key, _)| policy.keep_local(key));
            fields.append(&mut local.0);
            fields.extend(policy.read_overrides(true).cloned());
            Pax::from_fields(fields)
        } else if global.0.is_empty() || label {
            local
        } else {
            let mut fields = global.clone();
            fields.0.append(&mut local.0);
            fields
        };
        let get = |key: &[u8]| pax.get(key);
        let mut effective = header.clone();
        if label {
            effective.set_uid(0);
            effective.set_gid(0);
            effective.set_mode(0);
            effective.set_size(0);
        }
        if let Some(uid) = get(b"uid") {
            effective.set_uid(decimal(uid)?);
        }
        if let Some(gid) = get(b"gid") {
            effective.set_gid(decimal(gid)?);
        }
        let stored_size = get(b"size")
            .map(decimal)
            .transpose()?
            .unwrap_or(header_size);
        let path = pax.member_path().or(local_name.as_deref()).map_or_else(
            || effective.path().map(|path| path.into_owned()),
            |path| Ok(PathBuf::from(OsStr::from_bytes(path))),
        )?;
        ensure!(
            label || !path.as_os_str().is_empty(),
            "tar member with an empty name"
        );
        let dumpdir = ty.as_byte() == b'D';
        let kind = match ty {
            EntryType::Regular | EntryType::Continuous | EntryType::GNUSparse => Kind::File,
            EntryType::Directory => Kind::Directory,
            _ if dumpdir => Kind::Directory,
            EntryType::Symlink | EntryType::Link => {
                let target = get(b"linkpath")
                    .or(local_link.as_deref())
                    .map_or_else(
                        || {
                            effective
                                .link_name()
                                .map(|link| link.map(|path| path.into_owned()))
                        },
                        |link| Ok(Some(PathBuf::from(OsStr::from_bytes(link)))),
                    )?
                    .context("missing tar link target")?;
                if ty.is_symlink() {
                    Kind::Symlink(target)
                } else {
                    Kind::Hardlink(target)
                }
            }
            _ => Kind::Unsupported,
        };
        let mtime = get(b"mtime")
            .map(parse_time)
            .transpose()?
            .or_else(|| header_timestamp(&header).ok());
        let map_start = input.position;
        let continuation_name = wire_path.as_deref().unwrap_or(&path);
        let sparse_total = if ty == EntryType::GNUSparse {
            Some(
                header
                    .as_gnu()
                    .context("old sparse record without a GNU header")?
                    .real_size()?,
            )
        } else {
            get(b"GNU.sparse.realsize")
                .or_else(|| get(b"GNU.sparse.size"))
                .map(decimal)
                .transpose()?
        };
        if let Some((tracking, total)) = tracking.zip(sparse_total) {
            tracking.read_sparse_map(continuation_name, total);
        }
        let old_sparse = if ty == EntryType::GNUSparse {
            Some(old_sparse(&mut input, &header, stored_size)?)
        } else {
            None
        };
        let stored_at = input.position;
        let end = input
            .position
            .checked_add(stored_size)
            .and_then(|n| n.checked_add(padded_remaining(stored_size) as u64))
            .context("archive offset overflow")?;
        if let Some(tracking) = tracking.filter(|_| {
            sparse_total.is_none() && (matches!(kind, Kind::File) || dumpdir || stored_size != 0)
        }) {
            tracking.body(continuation_name, stored_at, stored_size, dumpdir)?;
        }
        let mut raw = (&mut input as &mut dyn Read).take(stored_size);
        if dumpdir {
            let contents = metadata_body(&mut raw, stored_size)?;
            pax.0.push((b"GNU.dumpdir".to_vec(), contents));
        }
        let sparse = if old_sparse.is_some() {
            old_sparse
        } else {
            pax_sparse(&mut raw, &pax)?
        };
        let sparse_range = sparse.as_ref().map(|layout| volume::SparseRange {
            map_start,
            data_start: stored_at + (stored_size - raw.limit()),
            data_len: raw.limit(),
            logical_len: layout.logical,
            inline_map: ty != EntryType::GNUSparse && stored_size != raw.limit(),
        });
        if let Some((tracking, range)) = tracking.zip(sparse_range) {
            tracking.read_sparse_body(continuation_name, range)?;
        }
        let size = sparse.as_ref().map_or(stored_size, |layout| layout.logical);
        let entry = Entry {
            path,
            kind,
            size,
            mode: effective.mode().unwrap_or(0o644),
            mtime,
        };
        let remaining = {
            let mut payload = Payload {
                raw,
                sparse,
                logical_read: 0,
                extent: 0,
                header_block,
                legacy_blocks: std::mem::take(&mut legacy_blocks),
            };
            visitor(
                &entry,
                &effective,
                &pax,
                &mut payload,
                RecordSpan {
                    start,
                    end,
                    data: stored_at,
                    stored_size,
                    sparse: sparse_range,
                    style: record_style,
                    extended,
                },
            )
            .with_context(|| format!("archive member {}", entry.path.display()))?;
            payload.raw.limit()
        };
        skip(&mut input, remaining)
            .with_context(|| format!("archive member {}", entry.path.display()))?;
        if let Some(tracking) = tracking {
            tracking.clear();
        }
        pad(&mut input, stored_size)?;
        start = end;
        if stop.is_some_and(std::cell::Cell::get) {
            break;
        }
    }
    ensure!(
        local.is_none() && long_name.is_none() && long_link.is_none(),
        "tar extension has no following member"
    );
    if streaming {
        if let Some(tracking) = tracking {
            tracking.drain()?;
        }
        before_drain();
        if drain {
            crate::copy(&mut input, &mut io::sink())?;
        }
    }
    Ok(())
}

fn known_keyword(key: &[u8]) -> bool {
    matches!(
        key,
        b"atime"
            | b"comment"
            | b"charset"
            | b"ctime"
            | b"gid"
            | b"gname"
            | b"linkpath"
            | b"mtime"
            | b"path"
            | b"size"
            | b"uid"
            | b"uname"
            | b"GNU.sparse.name"
            | b"GNU.sparse.major"
            | b"GNU.sparse.minor"
            | b"GNU.sparse.realsize"
            | b"GNU.sparse.numblocks"
            | b"GNU.sparse.size"
            | b"GNU.sparse.offset"
            | b"GNU.sparse.numbytes"
            | b"GNU.sparse.map"
            | b"GNU.dumpdir"
            | b"GNU.volume.label"
            | b"GNU.volume.filename"
            | b"GNU.volume.size"
            | b"GNU.volume.offset"
            | b"RHT.security.selinux"
            | b"SCHILY.acl.access"
            | b"SCHILY.acl.default"
    ) || key.starts_with(b"SCHILY.xattr")
}

pub fn header_timestamp(header: &Header) -> Result<FileTime> {
    let raw = &header.as_old().mtime;
    let seconds = if raw[0] == 0xff {
        let bytes: [u8; 8] = raw[raw.len() - 8..].try_into()?;
        ensure!(
            raw[..raw.len() - 8].iter().all(|&b| b == 0xff),
            "tar mtime overflows signed 64-bit seconds"
        );
        i64::from_be_bytes(bytes)
    } else {
        i64::try_from(header.mtime().map_err(corrupt_field)?)?
    };
    Ok(FileTime::from_unix_time(seconds, 0))
}

pub fn parse_time(bytes: &[u8]) -> Result<FileTime> {
    let (negative, bytes) = bytes
        .strip_prefix(b"-")
        .map_or((false, bytes), |rest| (true, rest));
    let split = bytes.iter().position(|&b| b == b'.');
    let (seconds, fraction) = split.map_or((bytes, &[][..]), |i| (&bytes[..i], &bytes[i + 1..]));
    let seconds = i128::from(decimal(seconds)?);
    ensure!(
        fraction.iter().all(u8::is_ascii_digit),
        "invalid PAX timestamp fraction"
    );
    let nanos = fraction
        .iter()
        .copied()
        .chain(std::iter::repeat(b'0'))
        .take(9)
        .fold(0, |total, digit| total * 10 + u32::from(digit - b'0'))
        + u32::from(
            negative
                && fraction
                    .get(9..)
                    .is_some_and(|extra| extra.iter().any(|&byte| byte != b'0')),
        );
    let value = (seconds * 1_000_000_000 + i128::from(nanos)) * if negative { -1 } else { 1 };
    Ok(FileTime::from_unix_time(
        i64::try_from(value.div_euclid(1_000_000_000))?,
        value.rem_euclid(1_000_000_000) as u32,
    ))
}

#[derive(Debug)]
pub struct Extent {
    pub offset: u64,
    pub length: u64,
}

struct Layout {
    logical: u64,
    extents: Vec<Extent>,
    terminal_hole: Option<u64>,
}

fn add_extent(extents: &mut Vec<Extent>, offset: u64, length: u64) -> Result<()> {
    ensure!(extents.len() < MAX_EXTENTS, "too many sparse extents");
    extents.push(Extent { offset, length });
    Ok(())
}

fn finish_layout(logical: u64, stored: u64, mut extents: Vec<Extent>) -> Result<Layout> {
    let mut previous_end = 0;
    let mut disk = 0u64;
    for extent in &extents {
        let end = extent
            .offset
            .checked_add(extent.length)
            .context("sparse extent overflow")?;
        ensure!(
            extent.offset >= previous_end && end <= logical,
            "sparse extents overlap or exceed the file size"
        );
        previous_end = end;
        disk = disk
            .checked_add(extent.length)
            .context("sparse payload overflow")?;
    }
    ensure!(
        disk == stored,
        "sparse extent sizes do not match stored payload"
    );
    let terminal_hole = extents
        .last()
        .filter(|extent| extent.length == 0)
        .map(|extent| extent.offset);
    extents.retain(|extent| extent.length != 0);
    Ok(Layout {
        logical,
        extents,
        terminal_hole,
    })
}

fn old_sparse(input: &mut dyn Read, header: &Header, stored: u64) -> Result<Layout> {
    fn pick(extents: &mut Vec<Extent>, sparse: &[GnuSparseHeader]) -> Result<()> {
        for item in sparse.iter().filter(|item| !item.is_empty()) {
            add_extent(extents, item.offset()?, item.length()?)?;
        }
        Ok(())
    }
    let gnu = header
        .as_gnu()
        .context("old sparse record without a GNU header")?;
    let mut extents = Vec::new();
    pick(&mut extents, &gnu.sparse)?;
    if gnu.is_extended() {
        // Bound the map even when many extension blocks contain no extents.
        for _ in 0..MAX_EXTENTS.div_ceil(21) {
            let mut extension = GnuExtSparseHeader::new();
            input.read_exact(extension.as_mut_bytes())?;
            pick(&mut extents, &extension.sparse)?;
            if !extension.is_extended() {
                return finish_layout(gnu.real_size()?, stored, extents);
            }
        }
        bail!("too many old GNU sparse extension blocks");
    }
    finish_layout(gnu.real_size()?, stored, extents)
}

fn pax_sparse(input: &mut Take<&mut dyn Read>, pax: &Pax) -> Result<Option<Layout>> {
    let Some(logical) = pax
        .get(b"GNU.sparse.realsize")
        .or_else(|| pax.get(b"GNU.sparse.size"))
    else {
        return Ok(None);
    };
    let logical = decimal(logical)?;
    let mut extents = Vec::new();
    if let Some(major) = pax.get(b"GNU.sparse.major") {
        ensure!(
            major == b"1" && pax.get(b"GNU.sparse.minor") == Some(b"0"),
            "unsupported PAX sparse version"
        );
        let before = input.limit();
        let count = sparse_line(input)?;
        ensure!(count <= MAX_EXTENTS as u64, "too many PAX sparse extents");
        for _ in 0..count {
            let offset = sparse_line(input)?;
            let length = sparse_line(input)?;
            add_extent(&mut extents, offset, length)?;
        }
        let map_size = before - input.limit();
        pad(input, map_size)?;
    } else if let Some(map) = pax.get(b"GNU.sparse.map") {
        if !map.is_empty() {
            let mut values = map.split(|&b| b == b',');
            while let Some(offset) = values.next() {
                let length = values.next().context("missing length in PAX sparse map")?;
                add_extent(&mut extents, decimal(offset)?, decimal(length)?)?;
            }
        }
    } else {
        let mut offset = None;
        for (key, value) in pax.records() {
            match key {
                b"GNU.sparse.offset" => {
                    ensure!(offset.is_none(), "duplicate offset in PAX sparse map");
                    offset = Some(decimal(value)?);
                }
                b"GNU.sparse.numbytes" => {
                    add_extent(
                        &mut extents,
                        offset.take().context("missing PAX sparse offset")?,
                        decimal(value)?,
                    )?;
                }
                _ => {}
            }
        }
        ensure!(offset.is_none(), "incomplete PAX sparse extent");
    }
    if let Some(count) = pax.get(b"GNU.sparse.numblocks") {
        ensure!(
            extents.len() as u64 == decimal(count)?,
            "incorrect PAX sparse extent count"
        );
    }
    Ok(Some(finish_layout(logical, input.limit(), extents)?))
}

// GNU sparse 1.0 embeds a decimal map in the data. No map field needs more
// than 20 decimal digits, so malformed fields cannot grow memory without bound.
fn sparse_line(input: &mut dyn Read) -> Result<u64> {
    let mut bytes = [0; 20];
    for i in 0..=bytes.len() {
        let mut byte = [0];
        input.read_exact(&mut byte)?;
        if byte[0] == b'\n' {
            return decimal(&bytes[..i]);
        }
        ensure!(
            i < bytes.len() && byte[0].is_ascii_digit(),
            "invalid GNU sparse map number"
        );
        bytes[i] = byte[0];
    }
    unreachable!()
}

pub struct Payload<'a> {
    raw: Take<&'a mut dyn Read>,
    sparse: Option<Layout>,
    logical_read: u64,
    extent: usize,
    header_block: u64,
    legacy_blocks: u64,
}

pub struct SparseOutput<'a> {
    pub extents: &'a [Extent],
    pub terminal_hole: Option<u64>,
    pub data: &'a mut dyn Read,
}

impl Payload<'_> {
    pub fn block(&self, after_header: bool) -> u64 {
        (self.header_block + u64::from(after_header)).saturating_sub(self.legacy_blocks)
    }

    pub fn sparse_output(&mut self) -> Option<SparseOutput<'_>> {
        let layout = self.sparse.as_ref()?;
        Some(SparseOutput {
            extents: &layout.extents,
            terminal_hole: layout.terminal_hole,
            data: &mut self.raw,
        })
    }

    pub fn is_sparse(&self) -> bool {
        self.sparse.is_some()
    }
}

impl Read for Payload<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let Some(layout) = &self.sparse else {
            return self.raw.read(buf);
        };
        if buf.is_empty() || self.logical_read == layout.logical {
            return Ok(0);
        }
        let extent = layout.extents.get(self.extent);
        let next_offset = extent.map_or(layout.logical, |extent| extent.offset);
        let count = if self.logical_read < next_offset {
            let count = (next_offset - self.logical_read).min(buf.len() as u64) as usize;
            buf[..count].fill(0);
            count
        } else {
            let extent = extent.expect("sparse reader inside an extent");
            let remaining = extent.offset + extent.length - self.logical_read;
            let size = remaining.min(buf.len() as u64) as usize;
            let count = self.raw.read(&mut buf[..size])?;
            if count == 0 {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated sparse extent",
                ));
            }
            if count as u64 == remaining {
                self.extent += 1;
            }
            count
        };
        self.logical_read += count as u64;
        Ok(count)
    }
}

impl EntryContent for Payload<'_> {
    fn write_file(&mut self, file: &mut File) -> io::Result<u64> {
        let Some(layout) = &self.sparse else {
            return crate::copy(&mut self.raw, file);
        };
        if self.logical_read != 0 {
            return Err(io::Error::other(
                "cannot restore holes after reading a sparse member",
            ));
        }
        for extent in &layout.extents {
            file.seek(SeekFrom::Start(extent.offset))?;
            if crate::copy(&mut (&mut self.raw).take(extent.length), file)? != extent.length {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated sparse extent",
                ));
            }
        }
        file.set_len(layout.logical)?;
        self.logical_read = layout.logical;
        Ok(layout.logical)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pax_values_are_byte_slices_of_the_declared_length() {
        let bytes = b"17 attr=\0a\nline\xff\n10 path=x\n";
        let values = Pax::from_bytes(bytes).unwrap();
        assert_eq!(values.get(b"attr"), Some(&b"\0a\nline\xff"[..]));
        assert_eq!(values.get(b"path"), Some(&b"x"[..]));
    }

    #[test]
    fn malformed_pax_lengths_are_rejected() {
        for bytes in [
            &b"0 a=b\n"[..],
            &b"99 a=b\n"[..],
            &b"999999999999999999999999999999999999 a=b\n"[..],
            &b"6 a=bx"[..],
            &b"5 =b\n"[..],
        ] {
            assert!(Pax::from_bytes(bytes).is_err(), "{bytes:?}");
        }
    }

    #[test]
    fn malformed_sparse_maps_cannot_reach_the_extractor() {
        for (logical, stored, extents) in [
            (
                3,
                3,
                vec![
                    Extent {
                        offset: 0,
                        length: 2,
                    },
                    Extent {
                        offset: 1,
                        length: 1,
                    },
                ],
            ),
            (
                2,
                1,
                vec![Extent {
                    offset: 2,
                    length: 1,
                }],
            ),
            (
                u64::MAX,
                2,
                vec![Extent {
                    offset: u64::MAX,
                    length: 2,
                }],
            ),
            (
                3,
                3,
                vec![Extent {
                    offset: 0,
                    length: 2,
                }],
            ),
        ] {
            assert!(finish_layout(logical, stored, extents).is_err());
        }
    }
}
