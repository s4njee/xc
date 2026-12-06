//! Cheap detection of archives, for a file manager that badges every file
//! in a listing (backlog BRW-7).
//!
//! [`probe`] reads the first 4 KiB of a file, and at most one more 4 KiB
//! block: either the end of the file, for a ZIP's end of central directory
//! (which finds a self-extracting ZIP) and the trailers of DMG and VHD
//! images, or the volume descriptor of an ISO 9660 image at 32 KiB.

use super::source::{FileSource, Identity, Source, read_at_most};
use crate::archive::Format;
use crate::codec::Filter;
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::Read;
use std::path::Path;

/// The most a probe reads from the start of a file, and from one other
/// place.
pub const PROBE_BLOCK: usize = 4096;

/// What kind of file a probe found.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ProbeKind {
    /// Many files in one: tar, ZIP, 7z, RAR, and others xc only names.
    Archive,
    /// One file, compressed: `.gz`, `.xz` and the rest, not holding a tar.
    Compressed,
    /// An image of a disk or file system, such as ISO 9660 or VHD.
    DiskImage,
}

/// What [`probe`] found out about a file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct FormatInfo {
    /// Archive, compressed file or disk image.
    pub kind: ProbeKind,
    /// The format's name for display, such as `tar.gz`, `ZIP` or `ISO 9660`.
    pub name: String,
    /// The MIME type, as the shared MIME-info database names it.
    pub mime: String,
    /// A freedesktop icon name to show it with, such as
    /// `package-x-generic`.
    pub icon: String,
    /// The archive format, when xc can open it ([`super::ArchiveIndex`]).
    pub format: Option<Format>,
    /// The compression of a compressed single file, which xc decompresses.
    pub filter: Option<Filter>,
    /// Bytes before the archive, as in a self-extracting ZIP.
    pub prefix: u64,
    /// Whether the kind came from the file's name rather than its
    /// contents: a bzip2 file shows nothing of its contents in 4 KiB, so
    /// `x.tar.bz2` is taken to hold a tar on its name's word.
    pub by_name: bool,
}

impl FormatInfo {
    fn new(kind: ProbeKind, name: &str, mime: &str) -> Self {
        let icon = match kind {
            ProbeKind::Archive => "package-x-generic",
            ProbeKind::Compressed => "application-x-compressed",
            ProbeKind::DiskImage => "media-optical",
        };
        Self {
            kind,
            name: name.into(),
            mime: mime.into(),
            icon: icon.into(),
            format: None,
            filter: None,
            prefix: 0,
            by_name: false,
        }
    }

    fn archive(format: Format) -> Self {
        let (name, mime) = match format {
            Format::Zip => ("ZIP", "application/zip"),
            Format::SevenZip => ("7z", "application/x-7z-compressed"),
            Format::Rar => ("RAR", "application/vnd.rar"),
            Format::Tar(filter) => match filter {
                Filter::None => ("tar", "application/x-tar"),
                Filter::Gzip => ("tar.gz", "application/x-compressed-tar"),
                Filter::Bzip2 => ("tar.bz2", "application/x-bzip2-compressed-tar"),
                Filter::Bzip3 => ("tar.bz3", "application/x-bzip3-compressed-tar"),
                Filter::Xz => ("tar.xz", "application/x-xz-compressed-tar"),
                Filter::Zstd => ("tar.zst", "application/x-zstd-compressed-tar"),
            },
        };
        Self {
            format: Some(format),
            ..Self::new(ProbeKind::Archive, name, mime)
        }
    }

    fn compressed(filter: Filter) -> Self {
        let (name, mime) = match filter {
            Filter::Gzip => ("gzip", "application/gzip"),
            Filter::Bzip2 => ("bzip2", "application/x-bzip2"),
            Filter::Bzip3 => ("bzip3", "application/x-bzip3"),
            Filter::Xz => ("xz", "application/x-xz"),
            Filter::Zstd => ("Zstandard", "application/zstd"),
            Filter::None => ("uncompressed", "application/octet-stream"),
        };
        Self {
            filter: Some(filter),
            ..Self::new(ProbeKind::Compressed, name, mime)
        }
    }

    fn disk(name: &str, mime: &str, icon: &str) -> Self {
        Self {
            icon: icon.into(),
            ..Self::new(ProbeKind::DiskImage, name, mime)
        }
    }
}

/// Find out whether the file at `path` is an archive, a compressed file or
/// a disk image, reading at most 4 KiB from its start and 4 KiB from one
/// other place. None for any other file, for a directory, and for a file
/// that cannot be read.
pub fn probe(path: impl AsRef<Path>) -> Option<FormatInfo> {
    let path = path.as_ref();
    let file = File::open(path).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let identity = Identity::of(&file).ok()?;
    probe_source(&FileSource { file, identity }, path)
}

fn is_tar_header(block: &[u8]) -> bool {
    if block.len() < 512 || block[..512].iter().all(|&byte| byte == 0) {
        return false;
    }
    if &block[257..262] == b"ustar" {
        return true;
    }
    // Old tar: no magic, so check the header's checksum.
    let field = &block[148..156];
    let mut digits = field
        .iter()
        .copied()
        .skip_while(|&byte| byte == b' ')
        .take_while(u8::is_ascii_digit);
    let Some(stored) = digits.try_fold(0u32, |sum, digit| {
        sum.checked_mul(8)?.checked_add(u32::from(digit - b'0'))
    }) else {
        return false;
    };
    let sum: u32 = block[..512]
        .iter()
        .enumerate()
        .map(|(at, &byte)| {
            if (148..156).contains(&at) {
                u32::from(b' ')
            } else {
                u32::from(byte)
            }
        })
        .sum();
    stored == sum
}

/// Whether the name says the file holds a tar: `x.tar.gz`, `x.tgz`.
fn named_tar(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    name.contains(".tar.")
        || [".tgz", ".taz", ".tbz", ".tbz2", ".tbz3", ".txz", ".tzst"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
}

/// A compressed file: a tar inside, or one file. Decoding the 4 KiB at hand
/// usually shows the first tar header; bzip2 and big zstd blocks need more
/// input than that, and then the name decides.
fn compressed(filter: Filter, head: &[u8], path: &Path) -> FormatInfo {
    let mut first = Vec::with_capacity(512);
    if let Ok(reader) = filter.reader(head) {
        let _ = reader.take(512).read_to_end(&mut first);
    }
    if first.len() == 512 {
        return if is_tar_header(&first) {
            FormatInfo::archive(Format::Tar(filter))
        } else {
            FormatInfo::compressed(filter)
        };
    }
    let mut info = if named_tar(path) {
        FormatInfo::archive(Format::Tar(filter))
    } else {
        FormatInfo::compressed(filter)
    };
    info.by_name = true;
    info
}

/// Disk images and archives xc does not read, known by a magic number at
/// the start.
fn other_magic(head: &[u8]) -> Option<FormatInfo> {
    let at = |offset: usize, magic: &[u8]| head.get(offset..offset + magic.len()) == Some(magic);
    Some(if at(0, b"vhdxfile") {
        FormatInfo::disk("VHDX", "application/x-vhdx-disk", "drive-harddisk")
    } else if at(0, b"conectix") {
        FormatInfo::disk("VHD", "application/x-vhd-disk", "drive-harddisk")
    } else if at(0, b"QFI\xfb") {
        FormatInfo::disk("QCOW", "application/x-qemu-disk", "drive-harddisk")
    } else if at(0, b"KDMV") || at(0, b"# Disk DescriptorFile") {
        FormatInfo::disk("VMDK", "application/x-vmdk-disk", "drive-harddisk")
    } else if at(0, b"hsqs") || at(0, b"sqsh") {
        FormatInfo::disk("SquashFS", "application/vnd.squashfs", "drive-harddisk")
    } else if at(0, b"MSWIM\0\0\0") {
        FormatInfo::disk("WIM", "application/x-ms-wim", "drive-harddisk")
    } else if at(512, b"EFI PART") {
        FormatInfo::disk(
            "GPT disk image",
            "application/x-raw-disk-image",
            "drive-harddisk",
        )
    } else if at(0, b"!<arch>\ndebian-binary") {
        FormatInfo::new(
            ProbeKind::Archive,
            "Debian package",
            "application/vnd.debian.binary-package",
        )
    } else if at(0, b"!<arch>\n") {
        FormatInfo::new(ProbeKind::Archive, "ar", "application/x-archive")
    } else if at(0, b"070701") || at(0, b"070702") || at(0, b"070707") {
        FormatInfo::new(ProbeKind::Archive, "cpio", "application/x-cpio")
    } else if at(0, b"MSCF\0\0\0\0") {
        FormatInfo::new(
            ProbeKind::Archive,
            "Cabinet",
            "application/vnd.ms-cab-compressed",
        )
    } else if at(0, b"\xed\xab\xee\xdb") {
        FormatInfo::new(ProbeKind::Archive, "RPM package", "application/x-rpm")
    } else {
        return None;
    })
}

/// Whether the 512-byte boot sector carries a plausible MBR partition
/// table.
fn mbr(head: &[u8]) -> bool {
    head.len() >= 512
        && head[510..512] == [0x55, 0xaa]
        && (0..4).all(|n| matches!(head[446 + 16 * n], 0x00 | 0x80))
        && (0..4).any(|n| head[446 + 16 * n + 4] != 0)
}

/// Find a ZIP's end of central directory in `tail`, the last bytes of a
/// file of `len` bytes, and return the bytes before the ZIP proper.
fn zip_prefix(tail: &[u8], len: u64) -> Option<u64> {
    let tail_start = len - tail.len() as u64;
    (0..tail.len().saturating_sub(21)).rev().find_map(|at| {
        let record = &tail[at..];
        if record[..4] != *b"PK\x05\x06" {
            return None;
        }
        let le16 = |o: usize| u64::from(u16::from_le_bytes([record[o], record[o + 1]]));
        let le32 = |o: usize| {
            u64::from(u32::from_le_bytes([
                record[o],
                record[o + 1],
                record[o + 2],
                record[o + 3],
            ]))
        };
        // The comment runs exactly to the end of the file.
        if 22 + le16(20) != record.len() as u64 {
            return None;
        }
        let eocd = tail_start + at as u64;
        let (size, offset) = (le32(12), le32(16));
        if offset == u64::from(u32::MAX) {
            return Some(0); // ZIP64: the 64-bit record has the offsets.
        }
        // The directory ends where this record starts; whatever is before
        // the offset it states is a prefix.
        eocd.checked_sub(size)?.checked_sub(offset)
    })
}

pub(crate) fn probe_source(source: &dyn Source, path: &Path) -> Option<FormatInfo> {
    let len = source.len();
    let mut head = vec![0; PROBE_BLOCK];
    let n = read_at_most(source, &mut head, 0).ok()?;
    head.truncate(n);
    if head.is_empty() {
        return None;
    }
    if let Some(container) = crate::archive::Container::detect(&head) {
        return Some(FormatInfo::archive(match container {
            crate::archive::Container::Zip => Format::Zip,
            crate::archive::Container::SevenZip => Format::SevenZip,
            crate::archive::Container::Rar => Format::Rar,
        }));
    }
    let filter = Filter::detect(&head);
    if filter != Filter::None {
        return Some(compressed(filter, &head, path));
    }
    if is_tar_header(&head) {
        return Some(FormatInfo::archive(Format::Tar(Filter::None)));
    }
    if let Some(info) = other_magic(&head) {
        return Some(info);
    }
    // The one other read: an ISO 9660 or UDF volume descriptor at 32 KiB
    // when the start looks like a system area, else the end of the file.
    let system_area = head.len() >= 512 && (head[..16].iter().all(|&b| b == 0) || mbr(&head));
    if system_area && len >= 32 * 1024 + 6 {
        let mut descriptor = [0u8; 6];
        read_at_most(source, &mut descriptor, 32 * 1024).ok()?;
        return match &descriptor[1..6] {
            b"CD001" => Some(FormatInfo::disk(
                "ISO 9660",
                "application/x-cd-image",
                "media-optical",
            )),
            b"BEA01" | b"NSR02" | b"NSR03" => Some(FormatInfo::disk(
                "UDF",
                "application/x-cd-image",
                "media-optical",
            )),
            _ if mbr(&head) => Some(FormatInfo::disk(
                "disk image",
                "application/x-raw-disk-image",
                "drive-harddisk",
            )),
            _ => None,
        };
    }
    let tail_len = (len as usize).min(PROBE_BLOCK);
    let mut tail = vec![0; tail_len];
    let n = read_at_most(source, &mut tail, len - tail_len as u64).ok()?;
    if n != tail_len {
        return None;
    }
    if let Some(prefix) = zip_prefix(&tail, len) {
        return Some(FormatInfo {
            prefix,
            ..FormatInfo::archive(Format::Zip)
        });
    }
    let trailer = tail_len.checked_sub(512).map(|at| &tail[at..]);
    match trailer {
        Some(trailer) if trailer.starts_with(b"koly") => Some(FormatInfo::disk(
            "Apple disk image",
            "application/x-apple-diskimage",
            "drive-harddisk",
        )),
        Some(trailer) if trailer.starts_with(b"conectix") => Some(FormatInfo::disk(
            "VHD",
            "application/x-vhd-disk",
            "drive-harddisk",
        )),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::super::source::recording::Recording;
    use super::*;

    #[test]
    fn a_probe_reads_one_block_and_at_most_one_more() {
        let mut sfx = vec![b'M', b'Z'];
        sfx.resize(100_000, 0x90);
        let stub = sfx.len() as u64;
        // A minimal ZIP: one empty end of central directory.
        sfx.extend(b"PK\x05\x06");
        sfx.extend([0; 8]);
        sfx.extend(0u32.to_le_bytes());
        sfx.extend(0u32.to_le_bytes());
        sfx.extend(0u16.to_le_bytes());
        let mut iso = vec![0; 40_000];
        iso[32 * 1024 + 1..32 * 1024 + 6].copy_from_slice(b"CD001");
        type Case = (&'static str, Vec<u8>, Option<(&'static str, u64)>);
        let cases: [Case; 4] = [
            ("setup.exe", sfx, Some(("ZIP", stub))),
            ("disc.iso", iso, Some(("ISO 9660", 0))),
            ("big.bin", vec![7; 1_000_000], None),
            ("tiny", vec![1, 2, 3], None),
        ];
        for (name, bytes, expected) in cases {
            let recording = Recording::new(bytes);
            let info = probe_source(&*recording, Path::new(name));
            assert_eq!(
                info.as_ref().map(|info| (info.name.as_str(), info.prefix)),
                expected,
                "{name}"
            );
            let reads = recording.take();
            assert!(reads.len() <= 2, "{name}: {reads:?}");
            assert!(
                reads.iter().all(|&(_, n)| n <= PROBE_BLOCK),
                "{name}: {reads:?}"
            );
        }
    }
}
