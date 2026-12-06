//! Discover filesystem holes and encode GNU and POSIX/PAX sparse maps.
use super::Style;
use super::metadata::Fields;
use crate::error::{Context, Result, bail, ensure};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use tar::{EntryType, GnuExtSparseHeader, GnuSparseHeader, Header};

const BLOCK: usize = 512;
const MAX_EXTENTS: usize = 1_000_000;

#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoleDetection {
    #[default]
    Seek,
    Raw,
}

#[derive(Default)]
pub struct SparseOptions {
    pub enabled: bool,
    pub detection: HoleDetection,
    pub version: Option<(u32, u32)>,
}

#[derive(Clone, Copy, Debug)]
struct Extent {
    offset: u64,
    length: u64,
}

pub(super) struct SparseMap {
    logical: u64,
    extents: Vec<Extent>,
}

impl SparseOptions {
    pub(super) fn discover(&self, file: &mut File, size: u64) -> Result<Option<SparseMap>> {
        if !self.enabled || size == 0 || file.metadata()?.blocks().saturating_mul(512) >= size {
            return Ok(None);
        }
        let mut extents = match self.detection {
            HoleDetection::Seek => {
                if let Some(map) = seek_extents(file, size)? {
                    map
                } else {
                    raw_extents(file, size)?
                }
            }
            HoleDetection::Raw => raw_extents(file, size)?,
        };
        let last_end = extents
            .last()
            .map_or(0, |entry| entry.offset + entry.length);
        if extents.len() == 1 && extents[0].offset == 0 && last_end == size {
            file.rewind()?;
            return Ok(None);
        }
        if last_end < size {
            push_extent(&mut extents, size, 0)?;
        }
        file.rewind()?;
        Ok(Some(SparseMap {
            logical: size,
            extents,
        }))
    }
}

fn push_extent(entries: &mut Vec<Extent>, offset: u64, length: u64) -> Result<()> {
    if length != 0 {
        if let Some(last) = entries.last_mut() {
            if last.offset + last.length == offset {
                last.length += length;
                return Ok(());
            }
        }
    }
    ensure!(entries.len() < MAX_EXTENTS, "too many sparse extents");
    entries.push(Extent { offset, length });
    Ok(())
}

fn seek_extents(file: &mut File, size: u64) -> Result<Option<Vec<Extent>>> {
    let mut entries = Vec::new();
    let mut position = 0;
    let offset = |position: u64, whence| -> io::Result<u64> {
        let position = libc::off_t::try_from(position).map_err(io::Error::other)?;
        // SAFETY: file stays alive during the seek and no other thread uses this handle.
        let offset = unsafe { libc::lseek(file.as_raw_fd(), position, whence) };
        offset.try_into().map_err(|_| io::Error::last_os_error())
    };
    while position < size {
        crate::check_interrupt()?;
        let start = match offset(position, libc::SEEK_DATA) {
            Ok(data) => data,
            Err(error) if error.raw_os_error() == Some(libc::ENXIO) => break,
            Err(error)
                if error.raw_os_error() == Some(libc::EINVAL)
                    || error.kind() == io::ErrorKind::Unsupported =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error).context("finding sparse data"),
        };
        if start >= size {
            break;
        }
        let end = match offset(start, libc::SEEK_HOLE) {
            Ok(hole) => hole.min(size),
            Err(error)
                if error.raw_os_error() == Some(libc::EINVAL)
                    || error.kind() == io::ErrorKind::Unsupported =>
            {
                return Ok(None);
            }
            Err(error) => return Err(error).context("finding sparse hole"),
        };
        ensure!(
            start >= position && end > start,
            "filesystem returned an invalid sparse extent"
        );
        push_extent(&mut entries, start, end - start)?;
        position = end;
    }
    Ok(Some(entries))
}

fn raw_extents(file: &mut File, size: u64) -> Result<Vec<Extent>> {
    let mut entries = Vec::new();
    let mut position = 0;
    let mut buffer = [0; 64 * 1024];
    file.rewind()?;
    while position < size {
        crate::check_interrupt()?;
        let n = (size - position).min(buffer.len() as u64) as usize;
        file.read_exact(&mut buffer[..n])?;
        for (i, block) in buffer[..n].chunks(BLOCK).enumerate() {
            if block.iter().any(|&byte| byte != 0) {
                push_extent(
                    &mut entries,
                    position + (i * BLOCK) as u64,
                    block.len() as u64,
                )?;
            }
        }
        position += n as u64;
    }
    Ok(entries)
}

impl SparseMap {
    pub(super) fn prepare(
        &self,
        header: &mut Header,
        style: Style,
        options: &SparseOptions,
        name: &[u8],
        pax: &mut Fields,
    ) -> Result<Vec<u8>> {
        let bytes = self.extents.iter().map(|item| item.length).sum::<u64>();
        if style == Style::Gnu {
            header.set_entry_type(EntryType::GNUSparse);
            header.set_size(bytes);
            let gnu = header
                .as_gnu_mut()
                .context("sparse archive needs a GNU header")?;
            gnu.set_real_size(self.logical);
            let mut prefix = Vec::new();
            let embedded = gnu.sparse.len();
            fill(&mut gnu.sparse, &self.extents);
            if let Some(rest) = self.extents.get(embedded..).filter(|rest| !rest.is_empty()) {
                gnu.set_is_extended(true);
                let length = GnuExtSparseHeader::new().sparse.len();
                let mut chunks = rest.chunks(length).peekable();
                while let Some(extents) = chunks.next() {
                    let mut record = GnuExtSparseHeader::new();
                    fill(&mut record.sparse, extents);
                    record.set_is_extended(chunks.peek().is_some());
                    prefix.extend_from_slice(record.as_bytes());
                }
            }
            return Ok(prefix);
        }
        ensure!(
            style == Style::Pax,
            "sparse archives require GNU or POSIX/PAX format"
        );
        let mut map = Vec::new();
        match options.version.unwrap_or((1, 0)) {
            version @ ((0, 0) | (0, 1)) => {
                field(pax, b"GNU.sparse.size", self.logical);
                field(pax, b"GNU.sparse.numblocks", self.extents.len() as u64);
                if version == (0, 0) {
                    for extent in &self.extents {
                        field(pax, b"GNU.sparse.offset", extent.offset);
                        field(pax, b"GNU.sparse.numbytes", extent.length);
                    }
                } else {
                    pax.push((b"GNU.sparse.name".to_vec(), name.to_vec()));
                    for (i, extent) in self.extents.iter().enumerate() {
                        if i != 0 {
                            map.push(b',');
                        }
                        write!(&mut map, "{},{}", extent.offset, extent.length)?;
                    }
                    pax.push((b"GNU.sparse.map".to_vec(), std::mem::take(&mut map)));
                }
            }
            (1, 0) => {
                field(pax, b"GNU.sparse.major", 1);
                field(pax, b"GNU.sparse.minor", 0);
                pax.push((b"GNU.sparse.name".to_vec(), name.to_vec()));
                field(pax, b"GNU.sparse.realsize", self.logical);
                writeln!(&mut map, "{}", self.extents.len())?;
                for extent in &self.extents {
                    writeln!(&mut map, "{}\n{}", extent.offset, extent.length)?;
                }
                map.resize(map.len().next_multiple_of(BLOCK), 0);
            }
            (major, minor) => bail!("unsupported PAX sparse version {major}.{minor}"),
        }
        header.set_size(
            bytes
                .checked_add(map.len() as u64)
                .context("sparse archive size overflow")?,
        );
        Ok(map)
    }

    pub(super) fn read_from<'a>(&'a self, file: &'a mut File) -> impl Read + 'a {
        ExtentReader {
            file,
            entries: self.extents.iter(),
            remaining: 0,
        }
    }
}

fn fill(destination: &mut [GnuSparseHeader], extents: &[Extent]) {
    for (entry, extent) in destination.iter_mut().zip(extents) {
        entry.set_offset(extent.offset);
        entry.set_length(extent.length);
    }
}

fn field(pax: &mut Fields, key: &[u8], value: u64) {
    pax.push((key.to_vec(), value.to_string().into_bytes()));
}

struct ExtentReader<'a> {
    file: &'a mut File,
    entries: std::slice::Iter<'a, Extent>,
    remaining: u64,
}

impl Read for ExtentReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        crate::check_interrupt()?;
        if buf.is_empty() {
            return Ok(0);
        }
        if self.remaining == 0 {
            let Some(entry) = self.entries.find(|entry| entry.length != 0) else {
                return Ok(0);
            };
            self.file.seek(SeekFrom::Start(entry.offset))?;
            self.remaining = entry.length;
        }
        let n = self.remaining.min(buf.len() as u64) as usize;
        let n = self.file.read(&mut buf[..n])?;
        if n == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "sparse input shrank while archiving",
            ));
        }
        self.remaining -= n as u64;
        Ok(n)
    }
}
