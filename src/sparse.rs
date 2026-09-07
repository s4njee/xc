//! Sparse-file extent detection and hole-aware I/O (A10).
//!
//! Create-time detection uses `SEEK_HOLE`/`SEEK_DATA` so hole bytes are never
//! read from disk. When the platform or filesystem cannot expose holes the
//! portable fallback is a dense entry (holes become zero bytes), which keeps
//! archives readable everywhere at the cost of space.
//!
//! The tar container stores detected holes with the GNU sparse layout
//! (typeflag `S`, map in the GNU header plus chained extension headers).
//! Extraction replays the logical stream and skips all-zero runs so holes are
//! recreated on filesystems that support them.

use crate::error::Error;
use std::fs::File;
use std::io::{self, BufRead, Read, Seek, SeekFrom, Write};
use std::path::Path;

/// A contiguous run of real (non-hole) data in a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SparseBlock {
    pub offset: u64,
    pub len: u64,
}

/// The hole map of a sparse regular file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SparseMap {
    /// Logical file size in bytes.
    pub logical_size: u64,
    /// Runs of data in ascending order, without any zero-length markers.
    /// Holes are the gaps between runs and the tail after the final run up to
    /// `logical_size`.
    pub data_blocks: Vec<SparseBlock>,
    /// Sum of `data_blocks[..].len` — the bytes the archive must store.
    pub on_disk_size: u64,
}

impl SparseMap {
    /// True when there is at least one hole worth representing.
    ///
    /// Asked of the coverage, not the shape of the block list. The previous
    /// form called a map sparse whenever it was anything other than one extent
    /// spanning the file — which is true of two *adjacent* extents that
    /// between them cover every byte, a map with no hole in it at all.
    ///
    /// That is not hypothetical. APFS can report a hole boundary that the next
    /// `SEEK_DATA` immediately contradicts, and the scan below then emits two
    /// touching blocks. The result was a map that answered "sparse" while its
    /// own extents summed to the full logical size — the intermittent failure
    /// recorded against S10, which reproduced roughly once in ten full test
    /// runs and never in isolation.
    pub fn is_sparse(&self) -> bool {
        self.data_blocks.iter().map(|block| block.len).sum::<u64>() < self.logical_size
    }

    /// Data blocks plus the trailing zero-length end marker the GNU sparse
    /// layout uses so readers can reconstruct a trailing hole.
    pub fn encoded_blocks(&self) -> Vec<SparseBlock> {
        let mut blocks = self.data_blocks.clone();
        blocks.push(SparseBlock {
            offset: self.logical_size,
            len: 0,
        });
        blocks
    }
}

/// Whether `meta` alone proves the file has no holes.
///
/// A file with at least as many bytes allocated as it is long cannot contain
/// one. Callers use this to skip both the `SEEK_DATA`/`SEEK_HOLE` probe and the
/// rewind it would make necessary. One-directional on purpose: a filesystem
/// that stores a dense file in fewer blocks (transparent compression) answers
/// `false` and falls through to probing, which is the safe direction.
pub fn is_provably_dense(meta: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.len() > 0 && meta.blocks().saturating_mul(512) >= meta.len()
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        false
    }
}

#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "dragonfly",
    target_os = "openbsd",
    target_os = "netbsd",
))]
pub fn detect_sparse_file(file: &File, meta: &std::fs::Metadata) -> io::Result<Option<SparseMap>> {
    let size = meta.len();
    if size == 0 {
        return Ok(None);
    }

    // A regular file with no allocated blocks is entirely holes.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if meta.blocks() == 0 {
            return Ok(Some(SparseMap {
                logical_size: size,
                data_blocks: Vec::new(),
                on_disk_size: 0,
            }));
        }
        // The converse, from the same `fstat`: a file with at least as many
        // bytes allocated as it is long cannot contain a hole, so there is
        // nothing for SEEK_DATA/SEEK_HOLE to find. Answering from metadata we
        // already have avoids probing every file in a tree that has no sparse
        // files in it -- which is most trees, and cost 2 `lseek` per entry.
        //
        // Deliberately one-directional: a filesystem that stores a dense file
        // in fewer blocks (transparent compression) fails this test and falls
        // through to the probe, which is the safe direction.
        if meta.blocks().saturating_mul(512) >= size {
            return Ok(None);
        }
    }

    let mut data_blocks = Vec::new();
    let mut on_disk_size = 0u64;
    let mut cursor = 0u64;
    loop {
        let data = match seek_cmd(file, cursor, SEEK_DATA) {
            Ok(offset) => offset,
            // ENXIO: no more data before EOF; the rest is a trailing hole.
            Err(e) if e.raw_os_error() == Some(libc::ENXIO) => break,
            // Any other error (unsupported whence, filesystem without hole
            // tracking, file changed mid-scan) degrades to the dense path.
            Err(_) => return Ok(None),
        };
        // A sparse map must never describe bytes beyond the size we opened.
        if data > size {
            return Ok(None);
        }
        let hole = match seek_cmd(file, data, SEEK_HOLE) {
            Ok(offset) => offset,
            Err(_) => return Ok(None),
        };
        if hole < data {
            return Ok(None);
        }
        // A filesystem that reports a zero-length hole at the data start (or
        // fails to advance) cannot give us a usable map; fall back to dense.
        if hole == data {
            return Ok(None);
        }
        let len = hole - data;
        if len > 0 {
            data_blocks.push(SparseBlock { offset: data, len });
            on_disk_size = on_disk_size
                .checked_add(len)
                .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "sparse map overflow"))?;
        }
        cursor = hole;
        if cursor >= size {
            break;
        }
    }

    let map = SparseMap {
        logical_size: size,
        data_blocks,
        on_disk_size,
    };
    Ok(map.is_sparse().then_some(map))
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd",
    target_os = "dragonfly",
    target_os = "openbsd",
    target_os = "netbsd",
)))]
pub fn detect_sparse_file(
    _file: &File,
    _meta: &std::fs::Metadata,
) -> io::Result<Option<SparseMap>> {
    // SEEK_HOLE/SEEK_DATA are unavailable; the portable dense fallback applies.
    Ok(None)
}

#[cfg(unix)]
fn seek_cmd(file: &File, offset: u64, whence: libc::c_int) -> io::Result<u64> {
    use std::os::unix::io::AsRawFd;
    #[cfg(any(target_os = "linux", target_os = "android"))]
    let rc = unsafe { libc::lseek64(file.as_raw_fd(), offset as i64, whence) };
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    let rc = unsafe { libc::lseek(file.as_raw_fd(), offset as i64, whence) };
    if rc < 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(rc as u64)
    }
}

#[cfg(unix)]
const SEEK_DATA: libc::c_int = libc::SEEK_DATA;
#[cfg(unix)]
const SEEK_HOLE: libc::c_int = libc::SEEK_HOLE;

/// Copy every data run (never a hole) into a private unlinked spool file.
///
/// Mirrors `crate::source::spool_regular_file`: the snapshot is verified before
/// and after reading so a source that changes mid-copy cannot produce a torn
/// archive member, and container writers start the member only after the spool
/// succeeds.
pub fn spool_sparse_extents(
    path: &Path,
    map: &SparseMap,
    snapshot: &crate::source::SourceSnapshot,
) -> Result<File, Error> {
    snapshot.verify(path)?;
    let mut input = File::open(path).map_err(|e| Error::io_path(path, e))?;
    let mut spool = tempfile::tempfile().map_err(Error::Io)?;
    for block in &map.data_blocks {
        // Impossible maps are rejected before any archive bytes are written.
        if block
            .offset
            .checked_add(block.len)
            .is_none_or(|end| end > map.logical_size)
        {
            return Err(Error::corrupt(format!(
                "{}: sparse extent [{}, {}) exceeds the {}-byte file",
                path.display(),
                block.offset,
                block.len,
                map.logical_size
            )));
        }
        input
            .seek(SeekFrom::Start(block.offset))
            .map_err(|e| Error::io_path(path, e))?;
        let mut limited = io::Read::take(&mut input, block.len);
        let copied = io::copy(&mut limited, &mut spool).map_err(|e| Error::io_path(path, e))?;
        if copied != block.len {
            return Err(Error::io_path(
                path,
                io::Error::other("source shrank while its sparse extents were being read"),
            ));
        }
    }
    snapshot.verify(path)?;
    spool.seek(SeekFrom::Start(0)).map_err(Error::Io)?;
    Ok(spool)
}

/// Write a logical stream into `file` while converting all-zero runs into
/// holes instead of allocating zero bytes.
///
/// Hole bytes are never written; the file is extended to `logical_size` at the
/// end so trailing and skipped regions remain sparse on filesystems that
/// support sparse files, and read as zeros everywhere else.
pub fn copy_sparse<R: Read>(reader: &mut R, file: &mut File, logical_size: u64) -> io::Result<()> {
    let mut buf = vec![0u8; 64 * 1024];
    let mut logical_pos = 0u64;
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        if buf[..n].iter().all(|&byte| byte == 0) {
            // Pure zero run: leave it unwritten so it stays a hole.
            logical_pos += n as u64;
            continue;
        }
        if logical_pos != file.stream_position()? {
            file.seek(SeekFrom::Start(logical_pos))?;
        }
        file.write_all(&buf[..n])?;
        logical_pos += n as u64;
    }
    file.set_len(logical_size)?;
    Ok(())
}

/// Tar block size: the inline PAX sparse map is padded to this boundary.
const BLOCK_ALIGN: u64 = 512;

/// Upper bound on the sparse map of a single member. 16K entries cover
/// pathological fragments without allowing an untrusted archive to exhaust
/// memory during map validation.
const MAX_PAX_SPARSE_BLOCKS: u64 = 16 * 1024;

/// Copy a libarchive-style PAX GNU.sparse member into `file`.
///
/// bsdtar stores sparse files as a regular PAX member named
/// `GNUSparseFile.0/<name>` whose data begins with a decimal text map
/// (`<count>` then `count` lines of `offset\nnumbytes\n`) followed by the
/// packed data blocks. The PAX records carry the real name and logical size.
/// The map is validated before any archive bytes are trusted, and the packed
/// data is replayed at its declared offsets so holes are recreated.
pub fn copy_pax_sparse<R: Read>(reader: R, file: &mut File, realsize: u64) -> io::Result<()> {
    let mut reader = io::BufReader::with_capacity(64 * 1024, reader);
    let mut line = String::new();
    let mut consumed: u64 = 0;
    let mut read_line = |line: &mut String, reader: &mut io::BufReader<R>| -> io::Result<()> {
        line.clear();
        reader.read_line(line)?;
        consumed = consumed
            .checked_add(line.len() as u64)
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "PAX sparse map too long"))?;
        Ok(())
    };
    read_line(&mut line, &mut reader)?;
    let count: u64 = line
        .trim()
        .parse()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid PAX sparse map header"))?;
    if count > MAX_PAX_SPARSE_BLOCKS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("PAX sparse map has {count} blocks (limit {MAX_PAX_SPARSE_BLOCKS})"),
        ));
    }
    let mut blocks = Vec::with_capacity(count as usize);
    let mut previous_end = 0u64;
    for _ in 0..count {
        read_line(&mut line, &mut reader)?;
        let offset: u64 = line
            .trim()
            .parse()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid PAX sparse offset"))?;
        read_line(&mut line, &mut reader)?;
        let len: u64 = line
            .trim()
            .parse()
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "invalid PAX sparse length"))?;
        // Reject impossible maps: out of bounds, out of order, overlapping.
        let end = offset.checked_add(len).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "PAX sparse extent overflow")
        })?;
        if end > realsize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("PAX sparse extent [{offset}, {end}) exceeds the {realsize}-byte file"),
            ));
        }
        if offset < previous_end {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "out of order or overlapping PAX sparse extents",
            ));
        }
        previous_end = end;
        blocks.push(SparseBlock { offset, len });
    }
    // The inline text map is padded with NULs to the next 512-byte boundary;
    // data blocks start contiguously from there.
    let pad = (BLOCK_ALIGN - (consumed % BLOCK_ALIGN)) % BLOCK_ALIGN;
    let mut skipped = 0u64;
    let mut scratch = [0u8; 512];
    while skipped < pad {
        let n = reader.read(&mut scratch[..(pad - skipped).min(512) as usize])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "PAX sparse member ended inside its map padding",
            ));
        }
        skipped += n as u64;
    }
    replay_packed_sparse(&mut reader, file, realsize, &blocks)
}

/// Copy a GNU tar `GNU.sparse.map` PAX member into `file`.
///
/// The map PAX record uses decimal `count` followed by space-separated
/// `offset,length` pairs; the member data holds only the packed data blocks.
/// Malformed maps are rejected rather than materialized.
pub fn copy_pax_sparse_map<R: Read>(
    reader: R,
    file: &mut File,
    realsize: u64,
    map: &str,
) -> io::Result<()> {
    let mut tokens = map.split_whitespace();
    let count: usize = tokens
        .next()
        .and_then(|c| c.parse().ok())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "invalid GNU.sparse.map"))?;
    if count as u64 > MAX_PAX_SPARSE_BLOCKS {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("GNU.sparse.map has {count} blocks (limit {MAX_PAX_SPARSE_BLOCKS})"),
        ));
    }
    let mut blocks = Vec::with_capacity(count);
    let mut previous_end = 0u64;
    for _ in 0..count {
        let pair = tokens.next().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "truncated GNU.sparse.map")
        })?;
        let (offset, len) = pair.split_once(',').ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "malformed GNU.sparse.map pair")
        })?;
        let offset: u64 = offset.parse().map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "invalid GNU.sparse.map offset")
        })?;
        let len: u64 = len.parse().map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidData, "invalid GNU.sparse.map length")
        })?;
        let end = offset.checked_add(len).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "GNU.sparse.map extent overflow")
        })?;
        if end > realsize {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("GNU.sparse.map extent [{offset}, {end}) exceeds the {realsize}-byte file"),
            ));
        }
        if offset < previous_end {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "out of order or overlapping GNU.sparse.map extents",
            ));
        }
        previous_end = end;
        blocks.push(SparseBlock { offset, len });
    }
    replay_packed_sparse(reader, file, realsize, &blocks)
}

/// Replay packed sparse data at its declared offsets. Gaps stay unwritten so
/// they become holes; the file is extended to `realsize` at the end.
fn replay_packed_sparse<R: Read>(
    mut reader: R,
    file: &mut File,
    realsize: u64,
    blocks: &[SparseBlock],
) -> io::Result<()> {
    for block in blocks {
        if block.len == 0 {
            continue;
        }
        file.seek(SeekFrom::Start(block.offset))?;
        let mut limited = reader.by_ref().take(block.len);
        let copied = io::copy(&mut limited, file)?;
        if copied != block.len {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                format!(
                    "PAX sparse member is missing {}-byte data block at offset {}",
                    block.len, block.offset
                ),
            ));
        }
    }
    file.set_len(realsize)?;
    Ok(())
}

// Every test here makes a genuine sparse file with `pwrite` past a hole and
// reads `st_blocks` back, so the module as a whole is unix-only. Windows has
// its own, much shorter, expectation below.
#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::source::SourceSnapshot;
    use std::io::Cursor;
    use std::os::unix::fs::FileExt;
    use tempfile::tempdir;

    fn extents_of(file: &File) -> Vec<(u64, u64)> {
        let mut out = Vec::new();
        let mut cursor = 0u64;
        loop {
            let data = match seek_cmd(file, cursor, SEEK_DATA) {
                Ok(offset) => offset,
                Err(e) if e.raw_os_error() == Some(libc::ENXIO) => break,
                Err(_) => break,
            };
            let hole = seek_cmd(file, data, SEEK_HOLE).unwrap();
            out.push((data, hole));
            cursor = hole;
        }
        out
    }

    fn alloc_blocks(path: &std::path::Path) -> u64 {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(path).unwrap().blocks()
    }

    /// Create a genuine sparse file: truncate to `logical`, then `pwrite` data
    /// blocks. No fsync — syncing allocates everything on some APFS volumes.
    fn make_sparse(
        dir: &std::path::Path,
        name: &str,
        logical: u64,
        data: &[(u64, u64, u8)],
    ) -> std::path::PathBuf {
        let path = dir.join(name);
        let file = File::create(&path).unwrap();
        file.set_len(logical).unwrap();
        for &(off, len, byte) in data {
            file.write_at(&vec![byte; len as usize], off).unwrap();
        }
        drop(file);
        path
    }

    /// A test layout: (name, logical size, data blocks as (offset, len, byte)).
    type SparseLayout = (&'static str, u64, Vec<(u64, u64, u8)>);

    #[test]
    fn detects_leading_middle_trailing_and_allhole_layouts() {
        let dir = tempdir().unwrap();
        // Filesystems with eager allocators (some APFS volumes) quietly turn
        // the write-based layouts back into dense files; those platforms only
        // exercise the dense fallback, which is still correct. Where holes do
        // survive, detection must report a valid, bounded, non-dense map.
        let cases: Vec<SparseLayout> = vec![
            // leading hole
            (
                "lead",
                8 * 1024 * 1024,
                vec![(4 * 1024 * 1024, 2 * 1024 * 1024, 0xCC)],
            ),
            // middle hole
            (
                "mid",
                8 * 1024 * 1024,
                vec![
                    (0, 2 * 1024 * 1024, 0xAA),
                    (5 * 1024 * 1024, 2 * 1024 * 1024, 0xBB),
                ],
            ),
            // trailing hole
            ("trail", 8 * 1024 * 1024, vec![(0, 2 * 1024 * 1024, 0xDD)]),
            // all hole
            ("all", 6 * 1024 * 1024, vec![]),
        ];
        for (name, logical, blocks) in cases {
            let path = make_sparse(dir.path(), name, logical, &blocks);
            let meta = std::fs::metadata(&path).unwrap();
            let file = File::open(&path).unwrap();
            match detect_sparse_file(&file, &meta).unwrap() {
                None => {
                    // Dense fallback: the file really has no holes on this
                    // filesystem, so detection must agree.
                    assert_eq!(extents_of(&file), vec![(0, logical)], "{name}");
                }
                Some(map) => {
                    assert!(map.is_sparse(), "{name} should be sparse");
                    assert_eq!(map.logical_size, logical);
                    let mut previous_end = 0u64;
                    for block in &map.data_blocks {
                        assert!(block.offset >= previous_end, "{name}: unordered map");
                        assert!(
                            block.offset + block.len <= logical,
                            "{name}: extent out of bounds"
                        );
                        previous_end = block.offset + block.len;
                    }
                    let on_disk: u64 = map.data_blocks.iter().map(|b| b.len).sum();
                    assert!(on_disk < logical, "{name}: skeleton covers whole file");
                }
            }
        }
    }

    /// The regression behind the S10 flake: a scan that emits two touching
    /// extents describes a file with no hole, and must not be called sparse
    /// merely because the list has more than one entry.
    #[test]
    fn adjacent_extents_covering_the_file_are_not_sparse() {
        let whole = SparseMap {
            logical_size: 8 * 1024 * 1024,
            data_blocks: vec![
                SparseBlock {
                    offset: 0,
                    len: 2 * 1024 * 1024,
                },
                SparseBlock {
                    offset: 2 * 1024 * 1024,
                    len: 6 * 1024 * 1024,
                },
            ],
            on_disk_size: 8 * 1024 * 1024,
        };
        assert!(
            !whole.is_sparse(),
            "two touching extents covering the file leave no hole"
        );

        // The cases that are genuinely sparse still are.
        let gap = SparseMap {
            logical_size: 8 * 1024 * 1024,
            data_blocks: vec![
                SparseBlock {
                    offset: 0,
                    len: 2 * 1024 * 1024,
                },
                SparseBlock {
                    offset: 5 * 1024 * 1024,
                    len: 2 * 1024 * 1024,
                },
            ],
            on_disk_size: 4 * 1024 * 1024,
        };
        assert!(gap.is_sparse(), "a gap between extents is a hole");

        let trailing = SparseMap {
            logical_size: 8 * 1024 * 1024,
            data_blocks: vec![SparseBlock {
                offset: 0,
                len: 2 * 1024 * 1024,
            }],
            on_disk_size: 2 * 1024 * 1024,
        };
        assert!(trailing.is_sparse(), "a trailing hole is a hole");

        let all_hole = SparseMap {
            logical_size: 6 * 1024 * 1024,
            data_blocks: Vec::new(),
            on_disk_size: 0,
        };
        assert!(
            all_hole.is_sparse(),
            "an entirely unallocated file is sparse"
        );

        let dense = SparseMap {
            logical_size: 8 * 1024 * 1024,
            data_blocks: vec![SparseBlock {
                offset: 0,
                len: 8 * 1024 * 1024,
            }],
            on_disk_size: 8 * 1024 * 1024,
        };
        assert!(!dense.is_sparse(), "one full-file extent is dense");
    }

    #[test]
    fn detects_files_beyond_four_gib() {
        let dir = tempdir().unwrap();
        let logical = 5u64 * 1024 * 1024 * 1024;
        let path = make_sparse(
            dir.path(),
            "big",
            logical,
            &[
                (0, 65536, 0xEE),
                (4u64 * 1024 * 1024 * 1024 + 1024, 4096, 0xFF),
            ],
        );
        let meta = std::fs::metadata(&path).unwrap();
        let file = File::open(&path).unwrap();
        let Some(map) = detect_sparse_file(&file, &meta).unwrap() else {
            return; // filesystem cannot produce holes here
        };
        assert!(map.logical_size > 4 * 1024 * 1024 * 1024);
        for block in &map.data_blocks {
            assert!(
                block.offset + block.len <= map.logical_size,
                "extents stay in bounds"
            );
        }
        // On-disk data is far smaller than the logical size.
        assert!(
            map.on_disk_size < map.logical_size / 1000,
            "holes skip data"
        );
    }

    #[test]
    fn dense_file_reports_none() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("dense.bin");
        std::fs::write(&path, vec![0xABu8; 4096]).unwrap();
        let meta = std::fs::metadata(&path).unwrap();
        let file = File::open(&path).unwrap();
        assert_eq!(extents_of(&file), vec![(0, 4096)]);
        assert!(detect_sparse_file(&file, &meta).unwrap().is_none());
    }

    #[test]
    fn spool_sparse_extents_skips_holes_and_verifies() {
        let dir = tempdir().unwrap();
        let logical = 8 * 1024 * 1024;
        let path = make_sparse(
            dir.path(),
            "f",
            logical,
            &[(0, 1024 * 1024, 0xAA), (5 * 1024 * 1024, 1024 * 1024, 0xBB)],
        );
        let meta = std::fs::metadata(&path).unwrap();
        let Some(map) = detect_sparse_file(&File::open(&path).unwrap(), &meta).unwrap() else {
            return;
        };
        let snapshot = SourceSnapshot::capture(&path).unwrap();
        let mut spool = spool_sparse_extents(&path, &map, &snapshot).unwrap();
        let mut data = Vec::new();
        spool.read_to_end(&mut data).unwrap();
        assert_eq!(data.len() as u64, map.on_disk_size);
        assert_eq!(data.len() as u64, 2 * 1024 * 1024);
        assert_eq!(&data[..1024], &[0xAA; 1024]);
    }

    #[test]
    fn copy_pax_sparse_round_trips_inline_map() {
        // Craft a libarchive-style member: map text padded to 512, then data.
        let logical = 5 * 1024 * 1024;
        let blocks = vec![
            SparseBlock {
                offset: 0,
                len: 4096,
            },
            SparseBlock {
                offset: 4 * 1024 * 1024 + 512,
                len: 2048,
            },
        ];
        let mut member = String::new();
        member.push_str(&format!("{}\n", blocks.len()));
        for b in &blocks {
            member.push_str(&format!("{}\n{}\n", b.offset, b.len));
        }
        let mut stream = Vec::new();
        stream.extend_from_slice(member.as_bytes());
        let pad = (512 - (stream.len() % 512)) % 512;
        stream.extend(std::iter::repeat_n(0u8, pad));
        stream.extend_from_slice(&[0x11u8; 4096]);
        stream.extend_from_slice(&[0x22u8; 2048]);

        let dir = tempdir().unwrap();
        let out_path = dir.path().join("out.bin");
        let mut out = File::create(&out_path).unwrap();
        copy_pax_sparse(Cursor::new(stream), &mut out, logical).unwrap();

        let got = std::fs::read(&out_path).unwrap();
        assert_eq!(got.len(), logical as usize);
        assert!(got[..4096].iter().all(|&b| b == 0x11));
        assert!(got[4096..4 * 1024 * 1024 + 512].iter().all(|&b| b == 0));
        let seg = &got[4 * 1024 * 1024 + 512..4 * 1024 * 1024 + 512 + 2048];
        assert!(seg.iter().all(|&b| b == 0x22));
    }

    #[test]
    fn copy_pax_sparse_rejects_impossible_maps() {
        let dir = tempdir().unwrap();
        let out_path = dir.path().join("evil.bin");
        let mut out = File::create(&out_path).unwrap();

        // Overlapping extents.
        let err = copy_pax_sparse(
            Cursor::new("2\n0\n512\n256\n512\n".to_string()),
            &mut out,
            2048,
        )
        .unwrap_err();
        assert!(err.to_string().contains("out of order"), "{err}");

        // Extent beyond the declared logical size.
        let err = copy_pax_sparse(
            Cursor::new("2\n0\n512\n4096\n512\n".to_string()),
            &mut out,
            2048,
        )
        .unwrap_err();
        assert!(err.to_string().contains("exceeds"), "{err}");
    }

    #[test]
    fn copy_sparse_recreates_holes() {
        let dir = tempdir().unwrap();
        let out_path = dir.path().join("re.bin");
        let logical = 4 * 1024 * 1024 + 65536 * 2;
        let mut stream = Vec::new();
        stream.extend_from_slice(&[0xAA; 65536]);
        stream.extend(std::iter::repeat_n(0u8, 512 * 1024));
        stream.extend_from_slice(&[0xBB; 65536]);
        stream.extend(std::iter::repeat_n(0u8, 4 * 1024 * 1024)); // trailing hole
        let mut out = File::create(&out_path).unwrap();
        copy_sparse(&mut io::Cursor::new(stream), &mut out, logical).unwrap();
        let contents = std::fs::read(&out_path).unwrap();
        assert_eq!(&contents[..65536], &[0xAA; 65536]);
        assert!(contents[65536..65536 + 512 * 1024].iter().all(|&b| b == 0));
        assert_eq!(
            &contents[65536 + 512 * 1024..65536 * 2 + 512 * 1024],
            &[0xBB; 65536]
        );
        // The 512KB middle run and ~4MiB tail must not consume file blocks.
        assert!(alloc_blocks(&out_path) * 512 < logical, "holes stay holes");
    }
}

#[cfg(all(test, windows))]
mod windows_tests {
    use super::*;
    use std::io::Write;

    /// Windows reports every file dense. `FSCTL_QUERY_ALLOCATED_RANGES` could
    /// do better; until it exists, holes become zero bytes in the archive,
    /// which is the portable fallback the module comment describes.
    #[test]
    fn every_file_reports_dense() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f.bin");
        let mut file = File::create(&path).unwrap();
        file.write_all(&[7u8; 4096]).unwrap();
        file.set_len(1 << 20).unwrap();
        drop(file);

        let file = File::open(&path).unwrap();
        let meta = file.metadata().unwrap();
        assert!(detect_sparse_file(&file, &meta).unwrap().is_none());
        assert!(!is_provably_dense(&meta));
    }
}
