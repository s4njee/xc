//! Just enough of the 7z and RAR headers to say whether an archive is
//! solid and whether its headers are encrypted, which libarchive does not
//! report (backlog BRW-5). Anything unexpected gives "unknown", never an
//! error: libarchive has already read the archive.

use super::source::{Source, read_at_most};
use std::io::Read;

/// What the archive-level headers say.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Headers {
    pub solid: Option<bool>,
    pub encrypted_headers: bool,
    pub multi_volume: bool,
}

const SIGNATURE: [u8; 6] = [b'7', b'z', 0xbc, 0xaf, 0x27, 0x1c];
/// A decoded header larger than this is not decoded, to bound memory.
const MAX_HEADER: u64 = 64 << 20;

mod id {
    pub const END: u8 = 0x00;
    pub const HEADER: u8 = 0x01;
    pub const ARCHIVE_PROPERTIES: u8 = 0x02;
    pub const ADDITIONAL_STREAMS: u8 = 0x03;
    pub const MAIN_STREAMS: u8 = 0x04;
    pub const PACK_INFO: u8 = 0x06;
    pub const UNPACK_INFO: u8 = 0x07;
    pub const SUBSTREAMS_INFO: u8 = 0x08;
    pub const SIZE: u8 = 0x09;
    pub const CRC: u8 = 0x0a;
    pub const FOLDER: u8 = 0x0b;
    pub const UNPACK_SIZE: u8 = 0x0c;
    pub const NUM_UNPACK_STREAM: u8 = 0x0d;
    pub const ENCODED_HEADER: u8 = 0x17;
}

const COPY: &[u8] = &[0x00];
const LZMA: &[u8] = &[0x03, 0x01, 0x01];
const LZMA2: &[u8] = &[0x21];
const AES: &[u8] = &[0x06, 0xf1, 0x07, 0x01];

/// A cursor over header bytes. Every read fails with None at the end.
struct Bytes<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Bytes<'a> {
    fn byte(&mut self) -> Option<u8> {
        let byte = *self.data.get(self.at)?;
        self.at += 1;
        Some(byte)
    }

    fn take(&mut self, n: u64) -> Option<&'a [u8]> {
        let n = usize::try_from(n).ok()?;
        let slice = self.data.get(self.at..self.at.checked_add(n)?)?;
        self.at += n;
        Some(slice)
    }

    /// 7z's variable-length number: the leading one bits of the first byte
    /// count the bytes that follow.
    fn number(&mut self) -> Option<u64> {
        let first = self.byte()?;
        let mut mask = 0x80u8;
        let mut value = 0u64;
        for i in 0..8 {
            if first & mask == 0 {
                let high = u64::from(first & mask.wrapping_sub(1));
                return Some(value | (high << (8 * i)));
            }
            value |= u64::from(self.byte()?) << (8 * i);
            mask >>= 1;
        }
        Some(value)
    }

    /// A count that indexes something in memory.
    fn count(&mut self) -> Option<usize> {
        let n = self.number()?;
        // No real header has more items than it has bytes.
        (n <= self.data.len() as u64).then_some(n as usize)
    }

    fn bits(&mut self, n: usize) -> Option<Vec<bool>> {
        let bytes = self.take(n.div_ceil(8) as u64)?;
        Some(
            (0..n)
                .map(|i| bytes[i / 8] & (0x80 >> (i % 8)) != 0)
                .collect(),
        )
    }

    fn digests(&mut self, n: usize) -> Option<()> {
        let all = self.byte()?;
        let defined = if all == 0 {
            self.bits(n)?.into_iter().filter(|&bit| bit).count()
        } else {
            n
        };
        self.take(4 * defined as u64).map(drop)
    }
}

#[derive(Default)]
struct Coder {
    id: Vec<u8>,
    properties: Vec<u8>,
}

#[derive(Default)]
struct Folder {
    coders: Vec<Coder>,
    /// Out streams in all coders, and which are bound to another coder.
    outs: usize,
    bound_outs: Vec<usize>,
    sizes: Vec<u64>,
}

impl Folder {
    /// The folder's final size: its one out stream no bind pair uses.
    fn size(&self) -> Option<u64> {
        (0..self.outs)
            .find(|out| !self.bound_outs.contains(out))
            .and_then(|out| self.sizes.get(out).copied())
    }
}

#[derive(Default)]
struct Streams {
    pack_position: u64,
    pack_sizes: Vec<u64>,
    folders: Vec<Folder>,
    /// Files per folder; one each when the header leaves it out.
    unpack_streams: Option<Vec<u64>>,
}

fn folder(bytes: &mut Bytes) -> Option<Folder> {
    let mut folder = Folder::default();
    let mut ins = 0;
    for _ in 0..bytes.count()? {
        let flags = bytes.byte()?;
        if flags & 0x80 != 0 {
            return None; // Alternative methods: never written.
        }
        let mut coder = Coder {
            id: bytes.take(u64::from(flags & 0x0f))?.to_vec(),
            ..Coder::default()
        };
        if flags & 0x10 != 0 {
            ins += bytes.count()?;
            folder.outs += bytes.count()?;
        } else {
            ins += 1;
            folder.outs += 1;
        }
        if flags & 0x20 != 0 {
            let len = bytes.number()?;
            coder.properties = bytes.take(len)?.to_vec();
        }
        folder.coders.push(coder);
    }
    for _ in 0..folder.outs.checked_sub(1)? {
        bytes.number()?; // In index.
        folder.bound_outs.push(bytes.count()?);
    }
    let packed = ins.checked_sub(folder.outs - 1)?;
    if packed > 1 {
        for _ in 0..packed {
            bytes.number()?;
        }
    }
    Some(folder)
}

fn streams(bytes: &mut Bytes) -> Option<Streams> {
    let mut streams = Streams::default();
    loop {
        match bytes.byte()? {
            id::END => return Some(streams),
            id::PACK_INFO => {
                streams.pack_position = bytes.number()?;
                let n = bytes.count()?;
                loop {
                    match bytes.byte()? {
                        id::END => break,
                        id::SIZE => {
                            streams.pack_sizes =
                                (0..n).map(|_| bytes.number()).collect::<Option<_>>()?;
                        }
                        id::CRC => bytes.digests(n)?,
                        _ => return None,
                    }
                }
            }
            id::UNPACK_INFO => {
                if bytes.byte()? != id::FOLDER {
                    return None;
                }
                let n = bytes.count()?;
                if bytes.byte()? != 0 {
                    return None; // External folders: never written.
                }
                streams.folders = (0..n).map(|_| folder(bytes)).collect::<Option<_>>()?;
                if bytes.byte()? != id::UNPACK_SIZE {
                    return None;
                }
                for folder in &mut streams.folders {
                    folder.sizes = (0..folder.outs)
                        .map(|_| bytes.number())
                        .collect::<Option<_>>()?;
                }
                loop {
                    match bytes.byte()? {
                        id::END => break,
                        id::CRC => bytes.digests(streams.folders.len())?,
                        _ => return None,
                    }
                }
            }
            id::SUBSTREAMS_INFO => {
                // Only the counts matter here, and they come first; the
                // sizes and digests after them are not needed.
                if bytes.byte()? == id::NUM_UNPACK_STREAM {
                    streams.unpack_streams = Some(
                        (0..streams.folders.len())
                            .map(|_| bytes.number())
                            .collect::<Option<_>>()?,
                    );
                }
                return Some(streams);
            }
            _ => return None,
        }
    }
}

/// Decode the packed header that `streams` describes, if xc can.
fn decode_header(source: &dyn Source, streams: &Streams) -> Option<Vec<u8>> {
    let [folder] = streams.folders.as_slice() else {
        return None;
    };
    let [coder] = folder.coders.as_slice() else {
        return None;
    };
    let size = folder.size()?;
    let packed = *streams.pack_sizes.first()?;
    if size > MAX_HEADER || packed > MAX_HEADER {
        return None;
    }
    let mut data = vec![0; packed as usize];
    let start = 32u64.checked_add(streams.pack_position)?;
    if read_at_most(source, &mut data, start).ok()? != data.len() {
        return None;
    }
    match coder.id.as_slice() {
        COPY => Some(data),
        LZMA if coder.properties.len() == 5 => {
            // liblzma's "alone" format: properties, then the size.
            let alone = [&coder.properties[..], &size.to_le_bytes()[..], &data[..]].concat();
            let stream = xz2::stream::Stream::new_lzma_decoder(MAX_HEADER * 2).ok()?;
            let mut out = Vec::with_capacity(size as usize);
            xz2::read::XzDecoder::new_stream(&alone[..], stream)
                .take(size)
                .read_to_end(&mut out)
                .ok()?;
            (out.len() as u64 == size).then_some(out)
        }
        LZMA2 if coder.properties.len() == 1 => {
            lzma2(&data, coder.properties[0], size).filter(|out| out.len() as u64 == size)
        }
        _ => None,
    }
}

/// Decode raw LZMA2 data, whose dictionary size `property` gives, to at
/// most `size` bytes. 7z stores LZMA2 without the .xz container, so this
/// uses liblzma's raw decoder, which the `xz2` crate does not expose.
fn lzma2(data: &[u8], property: u8, size: u64) -> Option<Vec<u8>> {
    use lzma_sys::*;
    let dict_size = match property {
        40 => u32::MAX,
        0..40 => (2 | u32::from(property & 1)) << (property / 2 + 11),
        _ => return None,
    };
    // SAFETY: lzma_options_lzma is plain data, and zero is a valid start.
    let mut options: lzma_options_lzma = unsafe { std::mem::zeroed() };
    options.dict_size = dict_size;
    let filters = [
        lzma_filter {
            id: LZMA_FILTER_LZMA2,
            options: (&raw mut options).cast(),
        },
        lzma_filter {
            id: LZMA_VLI_UNKNOWN,
            options: std::ptr::null_mut(),
        },
    ];
    let mut out = vec![0u8; usize::try_from(size).ok()?];
    // SAFETY: a zeroed lzma_stream is LZMA_STREAM_INIT. The filters and
    // options outlive the call that reads them; the input and output
    // buffers outlive every lzma_code call, and lzma_end frees the stream
    // on every path.
    unsafe {
        let mut stream: lzma_stream = std::mem::zeroed();
        if lzma_raw_decoder(&mut stream, filters.as_ptr()) != LZMA_OK {
            lzma_end(&mut stream);
            return None;
        }
        stream.next_in = data.as_ptr();
        stream.avail_in = data.len();
        stream.next_out = out.as_mut_ptr();
        stream.avail_out = out.len();
        let result = loop {
            let before = (stream.avail_in, stream.avail_out);
            match lzma_code(&mut stream, LZMA_FINISH) {
                LZMA_STREAM_END => break true,
                LZMA_OK if stream.avail_out == 0 => break true,
                LZMA_OK if (stream.avail_in, stream.avail_out) != before => {}
                _ => break false,
            }
        };
        let written = out.len() - stream.avail_out;
        lzma_end(&mut stream);
        out.truncate(written);
        result.then_some(out)
    }
}

/// Read a 7z's headers.
pub(crate) fn seven_zip(source: &dyn Source) -> Headers {
    let mut headers = Headers::default();
    let mut start = [0u8; 32];
    if read_at_most(source, &mut start, 0).ok() != Some(32) || start[..6] != SIGNATURE {
        return headers;
    }
    let offset = u64::from_le_bytes(start[12..20].try_into().unwrap());
    let size = u64::from_le_bytes(start[20..28].try_into().unwrap());
    if size == 0 || size > MAX_HEADER {
        return headers;
    }
    let mut data = vec![0; size as usize];
    let Some(at) = 32u64.checked_add(offset) else {
        return headers;
    };
    if read_at_most(source, &mut data, at).ok() != Some(data.len()) {
        return headers;
    }
    let mut bytes = Bytes { data: &data, at: 0 };
    let decoded;
    match bytes.byte() {
        Some(id::HEADER) => {}
        Some(id::ENCODED_HEADER) => {
            let Some(packed) = streams(&mut bytes) else {
                return headers;
            };
            headers.encrypted_headers = packed
                .folders
                .iter()
                .flat_map(|folder| &folder.coders)
                .any(|coder| coder.id == AES);
            let Some(header) = decode_header(source, &packed) else {
                return headers;
            };
            decoded = header;
            bytes = Bytes {
                data: &decoded,
                at: 0,
            };
            if bytes.byte() != Some(id::HEADER) {
                return headers;
            }
        }
        _ => return headers,
    }
    headers.solid = main_streams(&mut bytes).map(|streams| {
        streams
            .unpack_streams
            .is_some_and(|counts| counts.iter().any(|&count| count > 1))
    });
    headers
}

/// The main streams of a decoded header, which starts after its
/// [`id::HEADER`] byte.
fn main_streams(bytes: &mut Bytes) -> Option<Streams> {
    loop {
        match bytes.byte()? {
            id::ARCHIVE_PROPERTIES => loop {
                if bytes.byte()? == 0 {
                    break;
                }
                let len = bytes.number()?;
                bytes.take(len)?;
            },
            id::ADDITIONAL_STREAMS => {
                streams(bytes)?;
            }
            id::MAIN_STREAMS => return streams(bytes),
            // Files only, or empty: nothing is packed, so nothing is solid.
            _ => return Some(Streams::default()),
        }
    }
}

/// A RAR 5 variable-length integer: seven bits a byte, low bits first.
fn vint(bytes: &mut Bytes) -> Option<u64> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = bytes.byte()?;
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

/// Read a RAR's main archive header.
pub(crate) fn rar(source: &dyn Source) -> Headers {
    let mut headers = Headers::default();
    let mut data = [0u8; 64];
    let n = read_at_most(source, &mut data, 0).unwrap_or(0);
    let data = &data[..n];
    if let Some(rest) = data.strip_prefix(b"Rar!\x1a\x07\x01\x00") {
        let mut bytes = Bytes { data: rest, at: 4 };
        let parsed = (|| {
            vint(&mut bytes)?; // Header size.
            let kind = vint(&mut bytes)?;
            if kind == 4 {
                return Some((true, None, false));
            }
            if kind != 1 {
                return None;
            }
            let flags = vint(&mut bytes)?;
            if flags & 1 != 0 {
                vint(&mut bytes)?;
            }
            if flags & 2 != 0 {
                vint(&mut bytes)?;
            }
            let archive = vint(&mut bytes)?;
            Some((false, Some(archive & 4 != 0), archive & 1 != 0))
        })();
        if let Some((encrypted, solid, volume)) = parsed {
            headers.encrypted_headers = encrypted;
            headers.solid = solid;
            headers.multi_volume = volume;
        }
    } else if let Some(rest) = data.strip_prefix(b"Rar!\x1a\x07\x00") {
        // RAR 4: CRC (2), type (1), flags (2).
        if rest.len() >= 5 && rest[2] == 0x73 {
            let flags = u16::from_le_bytes([rest[3], rest[4]]);
            headers.multi_volume = flags & 0x0001 != 0;
            headers.solid = Some(flags & 0x0008 != 0);
            headers.encrypted_headers = flags & 0x0080 != 0;
        }
    }
    headers
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_decode_like_7_zip_writes_them() {
        let read = |data: &[u8]| Bytes { data, at: 0 }.number();
        assert_eq!(read(&[0x7f]), Some(0x7f));
        assert_eq!(read(&[0x80, 0x80]), Some(0x80));
        assert_eq!(read(&[0xbf, 0xff]), Some(0x3fff));
        assert_eq!(read(&[0xc0, 0x00, 0x40]), Some(0x4000));
        assert_eq!(
            read(&[0xff, 1, 2, 3, 4, 5, 6, 7, 8]),
            Some(0x0807_0605_0403_0201)
        );
        assert_eq!(read(&[0x80]), None);
    }

    fn rar_of(bytes: &[u8]) -> Headers {
        let source = crate::browse::source::recording::Recording::new(bytes.to_vec());
        rar(&*source)
    }

    #[test]
    fn rar_main_headers_say_solid_volume_and_encrypted() {
        // RAR 4: marker, then the main header's CRC, type 0x73 and flags.
        let rar4 = |flags: u16| {
            let mut bytes = b"Rar!\x1a\x07\x00\0\0\x73".to_vec();
            bytes.extend(flags.to_le_bytes());
            bytes.extend([13, 0, 0, 0, 0, 0, 0, 0]);
            rar_of(&bytes)
        };
        assert_eq!(rar4(0).solid, Some(false));
        assert_eq!(rar4(0x0008).solid, Some(true));
        assert!(rar4(0x0001).multi_volume);
        assert!(rar4(0x0080).encrypted_headers);
        // RAR 5: signature, CRC, size, type 1, flags 0, archive flags.
        let rar5 = |archive: u8| {
            let mut bytes = b"Rar!\x1a\x07\x01\x00".to_vec();
            bytes.extend([0, 0, 0, 0, 3, 1, 0, archive]);
            rar_of(&bytes)
        };
        assert_eq!(rar5(0).solid, Some(false));
        assert_eq!(rar5(4).solid, Some(true));
        assert!(rar5(1).multi_volume);
        // An archive encryption header first: the headers are encrypted.
        let mut encrypted = b"Rar!\x1a\x07\x01\x00".to_vec();
        encrypted.extend([0, 0, 0, 0, 3, 4, 0, 0]);
        let headers = rar_of(&encrypted);
        assert!(headers.encrypted_headers);
        assert_eq!(headers.solid, None);
        assert_eq!(rar_of(b"not a rar"), Headers::default());
    }
}
