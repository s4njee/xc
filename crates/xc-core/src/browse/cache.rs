//! Indexes kept on disk, so that opening an unchanged archive again does not
//! read it again.
//!
//! One file per archive, named after a hash of the archive's canonical path.
//! It holds the archive's identity (path, size, modification time, device
//! and inode) and the index itself. A cached index is used only while all
//! of them still match.

use super::Facts;
use super::source::Identity;
use super::store::{Record, Store};
use crate::archive::Format;
use crate::codec::Filter;
use crate::error::{Context, Result};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, BufWriter, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

const MAGIC: &[u8; 8] = b"xcindex\0";
/// Raised whenever the layout below changes.
const VERSION: u32 = 2;
/// Records are stored in this machine's byte order.
const ORDER: u32 = 0x0102_0304;

/// A directory of cached archive indexes.
///
/// Give one to [`super::OpenOptions::cache`]. Entries for archives that
/// changed are rebuilt on the next open; nothing else removes them, so a
/// caller that cares about disk use clears the directory now and then.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexCache {
    dir: PathBuf,
}

impl IndexCache {
    /// A cache in `dir`, which is created when first written to.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// The usual place: `$XDG_CACHE_HOME/xc/index`, or
    /// `~/.cache/xc/index`. None without either variable.
    pub fn default_location() -> Option<PathBuf> {
        let base = std::env::var_os("XDG_CACHE_HOME")
            .filter(|dir| Path::new(dir).is_absolute())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|home| Path::new(&home).join(".cache")))?;
        Some(base.join("xc").join("index"))
    }

    /// The cache's directory.
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn file_for(&self, archive: &Path) -> PathBuf {
        // FNV-1a: stable across Rust releases, unlike the standard hasher.
        let hash = archive
            .as_os_str()
            .as_bytes()
            .iter()
            .fold(0xcbf2_9ce4_8422_2325u64, |hash, &byte| {
                (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
            });
        self.dir.join(format!("{hash:016x}.idx"))
    }

    /// The cached index of `archive`, if there is one for this identity.
    pub(crate) fn load(
        &self,
        archive: &Path,
        identity: &Identity,
    ) -> Option<(Format, Store, Facts)> {
        let mut file = fs::File::open(self.file_for(archive)).ok()?;
        read(&mut file, archive, identity).ok().flatten()
    }

    /// Keep the index of `archive`. A failure only means the next open
    /// reads the archive again, so it is not an error.
    pub(crate) fn save(
        &self,
        archive: &Path,
        identity: &Identity,
        format: Format,
        store: &Store,
        facts: &Facts,
    ) {
        let _ = (|| -> Result<()> {
            fs::create_dir_all(&self.dir)?;
            let mut temporary = tempfile::NamedTempFile::new_in(&self.dir)?;
            {
                let mut out = BufWriter::with_capacity(1 << 20, temporary.as_file_mut());
                write(&mut out, archive, identity, format, store, facts)?;
                out.flush()?;
            }
            temporary
                .persist(self.file_for(archive))
                .map_err(|error| error.error)
                .context("saving the index")?;
            Ok(())
        })();
    }
}

fn format_code(format: Format) -> u8 {
    match format {
        Format::Tar(filter) => match filter {
            Filter::None => 0,
            Filter::Gzip => 1,
            Filter::Bzip2 => 2,
            Filter::Bzip3 => 3,
            Filter::Xz => 4,
            Filter::Zstd => 5,
        },
        Format::Zip => 10,
        Format::SevenZip => 11,
        Format::Rar => 12,
    }
}

fn format_of(code: u8) -> Option<Format> {
    Some(match code {
        0 => Format::Tar(Filter::None),
        1 => Format::Tar(Filter::Gzip),
        2 => Format::Tar(Filter::Bzip2),
        3 => Format::Tar(Filter::Bzip3),
        4 => Format::Tar(Filter::Xz),
        5 => Format::Tar(Filter::Zstd),
        10 => Format::Zip,
        11 => Format::SevenZip,
        12 => Format::Rar,
        _ => return None,
    })
}

fn put_bytes(out: &mut impl Write, bytes: Option<&[u8]>) -> io::Result<()> {
    match bytes {
        None => out.write_all(&u64::MAX.to_le_bytes()),
        Some(bytes) => {
            out.write_all(&(bytes.len() as u64).to_le_bytes())?;
            out.write_all(bytes)
        }
    }
}

fn write(
    out: &mut impl Write,
    archive: &Path,
    identity: &Identity,
    format: Format,
    store: &Store,
    facts: &Facts,
) -> io::Result<()> {
    out.write_all(MAGIC)?;
    out.write_all(&VERSION.to_le_bytes())?;
    out.write_all(&ORDER.to_ne_bytes())?;
    put_bytes(out, Some(archive.as_os_str().as_bytes()))?;
    for value in [
        identity.len,
        identity.modified.0 as u64,
        identity.modified.1 as u64,
        identity.device,
        identity.inode,
    ] {
        out.write_all(&value.to_le_bytes())?;
    }
    let solid = match facts.solid {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    };
    out.write_all(&[
        format_code(format),
        u8::from(facts.encrypted_headers),
        solid,
        u8::from(facts.multi_volume),
    ])?;
    out.write_all(&facts.prefix.to_le_bytes())?;
    put_bytes(out, facts.comment.as_deref())?;
    put_bytes(out, facts.creator.as_deref().map(str::as_bytes))?;
    put_bytes(out, facts.format_name.as_deref().map(str::as_bytes))?;
    out.write_all(&(store.records.len() as u64).to_le_bytes())?;
    // SAFETY: Record is repr(C), all integers and without padding (its
    // size is asserted), so its bytes are fully initialized.
    let records = unsafe {
        std::slice::from_raw_parts(
            store.records.as_ptr().cast::<u8>(),
            std::mem::size_of_val(store.records.as_slice()),
        )
    };
    out.write_all(records)?;
    put_bytes(out, Some(&store.bytes))?;
    out.write_all(&(store.owners.len() as u64).to_le_bytes())?;
    for owner in &store.owners {
        put_bytes(out, Some(owner))?;
    }
    out.write_all(&(store.comments.len() as u64).to_le_bytes())?;
    for (id, comment) in &store.comments {
        out.write_all(&u64::from(*id).to_le_bytes())?;
        put_bytes(out, Some(comment))?;
    }
    Ok(())
}

fn get_u64(input: &mut impl Read) -> io::Result<u64> {
    let mut bytes = [0; 8];
    input.read_exact(&mut bytes)?;
    Ok(u64::from_le_bytes(bytes))
}

/// At most this many bytes for one string, so that a damaged cache cannot
/// ask for an impossible allocation.
const MAX_BYTES: u64 = 1 << 34;

fn get_bytes(input: &mut impl Read) -> io::Result<Option<Vec<u8>>> {
    let len = get_u64(input)?;
    if len == u64::MAX {
        return Ok(None);
    }
    if len > MAX_BYTES {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut bytes = Vec::new();
    input.take(len).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != len {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(Some(bytes))
}

fn read(
    input: &mut impl Read,
    archive: &Path,
    identity: &Identity,
) -> io::Result<Option<(Format, Store, Facts)>> {
    let mut header = [0u8; 16];
    input.read_exact(&mut header)?;
    if &header[..8] != MAGIC
        || header[8..12] != VERSION.to_le_bytes()
        || header[12..16] != ORDER.to_ne_bytes()
    {
        return Ok(None);
    }
    if get_bytes(input)?.as_deref() != Some(archive.as_os_str().as_bytes()) {
        return Ok(None);
    }
    let stored = [(); 5].map(|()| get_u64(input));
    let [len, seconds, nanos, device, inode] = stored;
    let stored = Identity {
        len: len?,
        modified: (seconds? as i64, nanos? as i64),
        device: device?,
        inode: inode?,
    };
    if stored != *identity {
        return Ok(None);
    }
    let mut codes = [0u8; 4];
    input.read_exact(&mut codes)?;
    let Some(format) = format_of(codes[0]) else {
        return Ok(None);
    };
    let prefix = get_u64(input)?;
    let text =
        |bytes: Option<Vec<u8>>| bytes.map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
    let facts = Facts {
        encrypted_headers: codes[1] != 0,
        solid: match codes[2] {
            1 => Some(false),
            2 => Some(true),
            _ => None,
        },
        multi_volume: codes[3] != 0,
        prefix,
        comment: get_bytes(input)?,
        creator: text(get_bytes(input)?),
        format_name: text(get_bytes(input)?),
    };
    let count = get_u64(input)?;
    let size = std::mem::size_of::<Record>() as u64;
    if count
        .checked_mul(size)
        .is_none_or(|bytes| bytes > MAX_BYTES)
    {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let mut records = vec![Record::default(); count as usize];
    // SAFETY: Record is plain integers, so any bytes make valid records,
    // and the slice covers exactly the vector's initialized elements.
    let bytes = unsafe {
        std::slice::from_raw_parts_mut(
            records.as_mut_ptr().cast::<u8>(),
            std::mem::size_of_val(records.as_slice()),
        )
    };
    input.read_exact(bytes)?;
    let names = get_bytes(input)?.ok_or(io::ErrorKind::InvalidData)?;
    let owners = (0..get_u64(input)?.min(1 << 24))
        .map(|_| get_bytes(input)?.ok_or_else(|| io::ErrorKind::InvalidData.into()))
        .collect::<io::Result<Vec<_>>>()?;
    let mut comments = BTreeMap::new();
    for _ in 0..get_u64(input)?.min(count) {
        let id = u32::try_from(get_u64(input)?).map_err(|_| io::ErrorKind::InvalidData)?;
        comments.insert(id, get_bytes(input)?.ok_or(io::ErrorKind::InvalidData)?);
    }
    // A record must not point outside the names it came with.
    let in_range = |start: u32, len: u32| u64::from(start) + u64::from(len) <= names.len() as u64;
    if !records.iter().all(|record| {
        in_range(record.name, record.name_len) && in_range(record.link, record.link_len)
    }) {
        return Ok(None);
    }
    Ok(Some((
        format,
        Store {
            records,
            bytes: names,
            owners,
            comments,
        },
        facts,
    )))
}
