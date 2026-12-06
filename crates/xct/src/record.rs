//! GNU tar size arguments and physical record framing.
use super::{Quoting, usage};
use anyhow::Result;
use std::ffi::OsStr;
use std::io::{self, BufRead, BufReader, Cursor, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use xc_core::codec::Filter;

const BLOCK: u64 = 512;

// GNU accepts one suffix byte for record size and tape length. A suffix
// without digits is one unit. Neither SI nor IEC multi-letter suffixes
// are accepted for these two options.
fn unit(byte: u8) -> Option<u64> {
    Some(match byte {
        b'c' => 1,
        b'w' => 2,
        b'b' => BLOCK,
        b'B' | b'k' | b'K' => 1024,
        b'm' | b'M' => 1024u64.pow(2),
        b'g' | b'G' => 1024u64.pow(3),
        b't' | b'T' => 1024u64.pow(4),
        b'P' => 1024u64.pow(5),
        _ => return None,
    })
}

fn quantity(arg: &OsStr, bare: u64, suffixes: bool) -> Option<u64> {
    let raw = arg.as_bytes();
    let start = raw
        .iter()
        .take_while(|&&b| matches!(b, b'\t'..=b'\r' | b' '))
        .count();
    let value = &raw[start..];
    let digits = value.strip_prefix(b"+").unwrap_or(value);
    let length = digits.iter().take_while(|b| b.is_ascii_digit()).count();
    if length == 0 {
        return match raw {
            [suffix] if suffixes => unit(*suffix),
            _ => None,
        };
    }
    let (digits, suffix) = digits.split_at(length);
    let number: u64 = std::str::from_utf8(digits).ok()?.parse().ok()?;
    let scale = match suffix {
        [] => bare,
        [suffix] if suffixes => unit(*suffix)?,
        _ => return None,
    };
    number.checked_mul(scale)
}

fn invalid(arg: &OsStr, description: &str) -> anyhow::Error {
    let mut name = Vec::new();
    Quoting::default()
        .diagnostic(&mut name, Path::new(arg))
        .expect("writing to a Vec");
    usage(
        2,
        format!("{}: {description}", String::from_utf8_lossy(&name)),
    )
}

pub(super) fn blocking_factor(arg: &OsStr) -> Result<usize> {
    quantity(arg, 1, false)
        .filter(|&count| count != 0 && count <= i32::MAX as u64)
        .and_then(|count| usize::try_from(count * BLOCK).ok())
        .ok_or_else(|| invalid(arg, "Invalid blocking factor"))
}

pub(super) fn record_size(arg: &OsStr) -> Result<usize> {
    let size = quantity(arg, 1, true)
        .and_then(|size| usize::try_from(size).ok())
        .ok_or_else(|| invalid(arg, "Invalid record size"))?;
    if size % BLOCK as usize != 0 {
        return Err(usage(2, "Record size must be a multiple of 512."));
    }
    Ok(size)
}

pub(super) fn tape_length(arg: &OsStr) -> Result<Option<u64>> {
    quantity(arg, 1024, true)
        .map(|size| (size != 0).then_some(size))
        .ok_or_else(|| invalid(arg, "Invalid tape length"))
}

pub(super) struct ReadLength {
    pub first: usize,
    pub blocks: usize,
    pub filemark: bool,
}

#[derive(Debug)]
struct Unaligned(usize);

impl std::fmt::Display for Unaligned {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let unit = if self.0 == 1 { "byte" } else { "bytes" };
        write!(f, "Unaligned block ({} {unit}) in archive", self.0)
    }
}

impl std::error::Error for Unaligned {}

pub(super) fn read_error(error: anyhow::Error) -> anyhow::Error {
    for cause in error.chain() {
        if let Some(unaligned) = cause.downcast_ref::<Unaligned>().or_else(|| {
            cause
                .downcast_ref::<io::Error>()
                .and_then(io::Error::get_ref)
                .and_then(|inner| inner.downcast_ref::<Unaligned>())
        }) {
            return super::fatal(unaligned);
        }
    }
    error
}

pub(super) fn read_physical(
    out: &mut [u8],
    full: bool,
    mut read: impl FnMut(&mut [u8]) -> io::Result<usize>,
) -> io::Result<ReadLength> {
    let mut read = |out: &mut [u8]| loop {
        xc_core::check_interrupt()?;
        match read(out) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => break result,
        }
    };
    let first = read(out)?;
    let mut filled = first;
    let mut filemark = first == 0;
    while !filemark && filled < out.len() && (full || filled % BLOCK as usize != 0) {
        let n = read(&mut out[filled..])?;
        if n == 0 {
            filemark = true;
        } else if !full {
            return Err(io::Error::other(Unaligned(filled)));
        } else {
            filled += n;
        }
    }
    Ok(ReadLength {
        first,
        blocks: filled / BLOCK as usize,
        filemark,
    })
}

pub(super) fn report_read_size(first: usize, requested: usize) {
    if first != 0 && first < requested && first % BLOCK as usize == 0 {
        let blocks = first / BLOCK as usize;
        let unit = if blocks == 1 { "block" } else { "blocks" };
        eprintln!("xct: Record size = {blocks} {unit}");
    }
}

// Frame plain tar data on nonseekable media. The initial compression
// probe has already fetched a physical chunk, which must be retained.
// As in GNU tar, only the initial probe implicitly enables reblocking.
pub(super) struct Reader<R> {
    raw: R,
    prefix: Cursor<Vec<u8>>,
    buffer: Vec<u8>,
    size: usize,
    next: usize,
    pending: usize,
    records: u64,
    eof: bool,
    full: bool,
    warn: bool,
}

impl<R> Reader<R> {
    pub fn new(raw: R, prefix: Vec<u8>, size: usize, full: bool, warn: bool) -> Self {
        Self {
            raw,
            prefix: Cursor::new(prefix),
            buffer: Vec::new(),
            size,
            next: 0,
            pending: 0,
            records: 0,
            eof: false,
            full,
            warn,
        }
    }

    pub fn into_inner(self) -> R {
        self.raw
    }
}

impl<R: Read> BufRead for Reader<R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.pending == self.next && !self.eof {
            if self.buffer.is_empty() {
                self.buffer
                    .try_reserve_exact(self.size)
                    .map_err(io::Error::other)?;
                self.buffer.resize(self.size, 0);
            }
            let first = self.records == 0;
            let record = read_physical(&mut self.buffer, first || self.full, |out| {
                let saved = self.prefix.read(out)?;
                if saved == 0 {
                    self.raw.read(out)
                } else {
                    Ok(saved)
                }
            })?;
            if first && self.warn {
                report_read_size(record.first, self.size);
            }
            self.next = 0;
            self.pending = record.blocks * BLOCK as usize;
            self.eof = record.filemark;
            self.records = self.records.saturating_add(1);
        }
        Ok(&self.buffer[self.next..self.pending])
    }

    fn consume(&mut self, amount: usize) {
        self.next = self.pending.min(self.next.saturating_add(amount));
    }
}

impl<R: Read> Read for Reader<R> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        let n = self.fill_buf()?.read(out)?;
        self.consume(n);
        Ok(n)
    }
}

impl<R: Read> xc_core::tarball::input::Input for Reader<R> {
    fn physical_records(&self) -> bool {
        true
    }

    fn rewind_prefix(&mut self) -> io::Result<bool> {
        if self.records == 1 {
            self.next = 0;
            return Ok(true);
        }
        Ok(false)
    }

    fn drain_after_read(&self) -> bool {
        false
    }
}

pub(super) enum Padding {
    None,
    Zeros,
    ZstdFrame,
}

impl From<Filter> for Padding {
    fn from(filter: Filter) -> Self {
        match filter {
            Filter::None => Self::None,
            Filter::Zstd => Self::ZstdFrame,
            _ => Self::Zeros,
        }
    }
}

pub(super) fn write_zstd_padding(out: &mut dyn Write, size: usize) -> io::Result<()> {
    // A skippable frame pads the medium without invalidating the stream.
    let payload = u32::try_from(size - 8)
        .map_err(|_| io::Error::other("Zstandard record padding exceeds frame size"))?;
    out.write_all(&0x184D_2A50u32.to_le_bytes())?;
    out.write_all(&payload.to_le_bytes())?;
    io::copy(&mut io::repeat(0).take(u64::from(payload)), out)?;
    Ok(())
}

/// Reblock compressed bytes going to a named byte stream. Unlike a tape
/// device, a FIFO can accept the rest of a partially completed write.
pub(super) struct Writer<W> {
    out: W,
    pending: Vec<u8>,
    size: usize,
    failed: bool,
}

impl<W: Write> Writer<W> {
    pub fn new(out: W, size: usize) -> io::Result<Self> {
        let mut pending = Vec::new();
        pending.try_reserve_exact(size).map_err(io::Error::other)?;
        Ok(Self {
            out,
            pending,
            size,
            failed: false,
        })
    }

    fn write_record(&mut self) -> io::Result<()> {
        xc_core::check_interrupt()?;
        self.out
            .write_all(&self.pending)
            .inspect_err(|_| self.failed = true)?;
        self.pending.clear();
        Ok(())
    }

    pub fn finish(mut self, padding: Padding) -> io::Result<()> {
        if !self.pending.is_empty() {
            match padding {
                Padding::None => self.write_record()?,
                Padding::Zeros => {
                    self.pending.resize(self.size, 0);
                    self.write_record()?;
                }
                Padding::ZstdFrame => {
                    let rest = self.size - self.pending.len();
                    let pad = if rest >= 8 { rest } else { rest + self.size };
                    write_zstd_padding(&mut self, pad)?;
                    debug_assert!(self.pending.is_empty());
                }
            }
        }
        self.out.flush()
    }
}

impl<W: Write> Write for Writer<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.failed {
            return Err(io::Error::other("archive stream write already failed"));
        }
        let n = buf.len().min(self.size - self.pending.len());
        self.pending.extend_from_slice(&buf[..n]);
        if self.pending.len() == self.size {
            self.write_record()?;
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        // The encoder's flush is not an archive record boundary.
        self.out.flush()
    }
}

// Some media pad compressed output to whole records. A padding check can
// only start after the last complete member, never inside its trailer.
pub(super) fn decode<'a>(filter: Filter, input: impl Read + 'a) -> Result<Box<dyn Read + 'a>> {
    let member = match filter {
        // XZ defines its own zero padding and validates it natively.
        Filter::None | Filter::Bzip3 | Filter::Xz => return filter.reader(input),
        Filter::Gzip => MemberCodec::Gzip,
        Filter::Bzip2 => MemberCodec::Bzip2,
        Filter::Zstd => MemberCodec::Zstd,
    };
    decode_frames(member, input)
}

pub(super) fn decode_lzma<'a>(input: impl Read + 'a) -> Result<Box<dyn Read + 'a>> {
    decode_frames(MemberCodec::Lzma, input)
}

fn decode_frames<'a>(codec: MemberCodec, input: impl Read + 'a) -> Result<Box<dyn Read + 'a>> {
    Ok(Box::new(Frames {
        codec,
        active: Some(Frame::new(codec, BufReader::new(input))?),
    }))
}

#[derive(Clone, Copy)]
enum MemberCodec {
    Gzip,
    Bzip2,
    Zstd,
    Lzma,
}

enum Frame<R: BufRead> {
    Gzip(flate2::bufread::GzDecoder<R>),
    Bzip2(bzip2::bufread::BzDecoder<R>),
    Zstd(zstd::stream::read::Decoder<'static, R>),
    Lzma(LzmaMember<R>),
}

impl<R: BufRead> Frame<R> {
    fn new(codec: MemberCodec, input: R) -> io::Result<Self> {
        Ok(match codec {
            MemberCodec::Gzip => Self::Gzip(flate2::bufread::GzDecoder::new(input)),
            MemberCodec::Bzip2 => Self::Bzip2(bzip2::bufread::BzDecoder::new(input)),
            MemberCodec::Zstd => {
                let mut decoder = zstd::stream::read::Decoder::with_buffer(input)?.single_frame();
                decoder.window_log_max(27)?;
                Self::Zstd(decoder)
            }
            MemberCodec::Lzma => Self::Lzma(LzmaMember {
                input,
                stream: xz2::stream::Stream::new_lzma_decoder(256 * 1024 * 1024)?,
                ended: false,
            }),
        })
    }

    fn input(self) -> R {
        match self {
            Self::Gzip(decoder) => decoder.into_inner(),
            Self::Bzip2(decoder) => decoder.into_inner(),
            Self::Zstd(decoder) => decoder.finish(),
            Self::Lzma(decoder) => decoder.input,
        }
    }

    fn read(&mut self, dest: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Gzip(decoder) => decoder.read(dest),
            Self::Bzip2(decoder) => decoder.read(dest),
            Self::Zstd(decoder) => decoder.read(dest),
            Self::Lzma(decoder) => decoder.read(dest),
        }
    }
}

struct LzmaMember<R> {
    input: R,
    stream: xz2::stream::Stream,
    ended: bool,
}

impl<R: BufRead> Read for LzmaMember<R> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        use xz2::stream::{Action, Status};
        // Keep the exact member boundary, even when liblzma reaches it
        // before the buffered input's trailing record padding.
        while !self.ended && !output.is_empty() {
            let input = self.input.fill_buf()?;
            let eof = input.is_empty();
            let before_in = self.stream.total_in();
            let before_out = self.stream.total_out();
            let status = self.stream.process(
                input,
                output,
                if eof { Action::Finish } else { Action::Run },
            )?;
            let consumed = (self.stream.total_in() - before_in) as usize;
            let produced = (self.stream.total_out() - before_out) as usize;
            self.input.consume(consumed);
            self.ended = status == Status::StreamEnd;
            if produced != 0 || self.ended {
                return Ok(produced);
            }
            if consumed == 0 {
                return Err(io::Error::new(
                    if eof {
                        io::ErrorKind::UnexpectedEof
                    } else {
                        io::ErrorKind::InvalidData
                    },
                    "incomplete LZMA archive member",
                ));
            }
        }
        Ok(0)
    }
}

struct Frames<R: BufRead> {
    codec: MemberCodec,
    active: Option<Frame<R>>,
}

impl<R: BufRead> Read for Frames<R> {
    fn read(&mut self, dest: &mut [u8]) -> io::Result<usize> {
        if dest.is_empty() {
            return Ok(0);
        }
        while let Some(frame) = &mut self.active {
            let n = frame.read(dest)?;
            if n != 0 {
                return Ok(n);
            }
            let mut input = self.active.take().unwrap().input();
            match input.fill_buf()?.first() {
                None => return Ok(0),
                Some(0) => loop {
                    let bytes = input.fill_buf()?;
                    if bytes.is_empty() {
                        return Ok(0);
                    }
                    if !bytes.iter().all(|&b| b == 0) {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "invalid compressed archive record padding",
                        ));
                    }
                    let n = bytes.len();
                    input.consume(n);
                },
                Some(_) => self.active = Some(Frame::new(self.codec, input)?),
            }
        }
        Ok(0)
    }
}
