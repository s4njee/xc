//! Browsing an archive without extracting it (backlog E2).
//!
//! [`ArchiveIndex::open`] reads an archive's list of entries once and keeps
//! it: for ZIP, its central directory; for tar, every header; for 7z and
//! RAR, the headers libarchive reports. Each entry has an [`EntryId`] and
//! its metadata, as [`EntryInfo`]. Fields the format does not store are
//! `None`, never zero: `docs/browsing.md` lists which formats store which.

mod store;
mod zip;

use crate::archive::{Container, Format};
use crate::codec::Filter;
use crate::entry::Kind;
use crate::error::{Context, Result};
use crate::progress::{Phase, Progress};
use crate::questions::Timestamp;
use crate::tarball::reader as tar_reader;
use crate::{Error, ErrorKind};
use serde::{Deserialize, Serialize};
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use store::{Builder, Record, Store, Time, flag, kind};

/// An entry's position in its archive, counting from zero in the order the
/// archive stores entries. It identifies the entry for as long as the
/// archive does not change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct EntryId(pub u32);

/// What an entry is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum EntryKind {
    /// A regular file.
    File,
    /// A directory.
    Directory,
    /// A symbolic link; see [`EntryInfo::link_target`].
    Symlink,
    /// A hard link to an earlier entry; see [`EntryInfo::link_target`].
    Hardlink,
    /// A device, FIFO or another kind xc does not extract.
    Other,
}

/// How an entry is compressed inside its archive. Only ZIP names a method
/// per entry; tar compresses the whole archive ([`Filter`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "method", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Method {
    /// Not compressed.
    Stored,
    /// Deflate.
    Deflate,
    /// Deflate64, which xc reads through libarchive.
    Deflate64,
    /// bzip2.
    Bzip2,
    /// LZMA.
    Lzma,
    /// PPMd, which xc reads through libarchive.
    Ppmd,
    /// xz.
    Xz,
    /// Zstandard.
    Zstd,
    /// A method xc does not know, by its number in the format.
    Other {
        /// The format's number for it.
        id: u16,
    },
}

impl Method {
    fn from_zip(id: u16) -> Self {
        match id {
            zip::STORED => Self::Stored,
            zip::DEFLATE => Self::Deflate,
            zip::DEFLATE64 => Self::Deflate64,
            zip::BZIP2 => Self::Bzip2,
            zip::LZMA => Self::Lzma,
            zip::PPMD => Self::Ppmd,
            zip::XZ => Self::Xz,
            zip::ZSTD => Self::Zstd,
            id => Self::Other { id },
        }
    }

    /// A short English name, such as "Deflate".
    pub fn label(self) -> String {
        match self {
            Self::Stored => "Stored".into(),
            Self::Deflate => "Deflate".into(),
            Self::Deflate64 => "Deflate64".into(),
            Self::Bzip2 => "bzip2".into(),
            Self::Lzma => "LZMA".into(),
            Self::Ppmd => "PPMd".into(),
            Self::Xz => "xz".into(),
            Self::Zstd => "Zstandard".into(),
            Self::Other { id } => format!("method {id}"),
        }
    }
}

/// One entry's metadata.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[non_exhaustive]
pub struct EntryInfo {
    /// Its position in the archive; also its original order.
    pub id: EntryId,
    /// Its name exactly as the archive stores it, for exact round trips.
    /// A directory's trailing `/` is left out.
    pub raw_name: Vec<u8>,
    /// Its name as text, decoded for display.
    pub name: String,
    /// What it is.
    pub kind: EntryKind,
    /// Its uncompressed size in bytes. Zero for directories and links.
    pub size: u64,
    /// The bytes it takes in the archive, when the format records it.
    pub packed_size: Option<u64>,
    /// Its compression method, for formats that compress each entry.
    pub method: Option<Method>,
    /// The CRC-32 of its contents, when the archive stores one.
    pub crc32: Option<u32>,
    /// Whether its contents are encrypted.
    pub encrypted: bool,
    /// Its permission bits, including setuid, setgid and sticky.
    pub mode: Option<u32>,
    /// Its owner's user id.
    pub uid: Option<u32>,
    /// Its group id.
    pub gid: Option<u32>,
    /// Its owner's user name.
    pub user: Option<String>,
    /// Its group name.
    pub group: Option<String>,
    /// When it was last modified.
    pub modified: Option<Timestamp>,
    /// When it was last read.
    pub accessed: Option<Timestamp>,
    /// When its metadata last changed.
    pub changed: Option<Timestamp>,
    /// When it was created.
    pub created: Option<Timestamp>,
    /// What a link points to: a path for a symlink, an earlier entry's
    /// name for a hard link.
    pub link_target: Option<String>,
    /// Whether the archive stores it as a sparse file.
    pub sparse: bool,
    /// Its comment, for formats with per-entry comments.
    pub comment: Option<String>,
}

/// Facts about the whole archive, gathered while indexing.
#[derive(Clone, Debug, Default)]
#[allow(dead_code)] // for archive information (BRW-5)
struct Facts {
    comment: Option<Vec<u8>>,
    creator: Option<String>,
    encrypted_headers: bool,
    /// libarchive's name for the format, such as "RAR5".
    format_name: Option<String>,
}

/// The file an index describes, to notice when it changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Identity {
    len: u64,
    modified: (i64, i64),
    device: u64,
    inode: u64,
}

impl Identity {
    fn of(file: &File) -> Result<Self> {
        let metadata = file.metadata()?;
        Ok(Self {
            len: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }
}

/// An archive's entries, read once and kept, for browsing.
///
/// Opening reads the archive's directory: ZIP's central directory, or
/// every tar or libarchive header. It does not read or decode member data,
/// except for compressed tar, where reaching each header means decoding
/// everything before it.
///
/// ```
/// use xc_core::browse::{ArchiveIndex, EntryKind};
/// use xc_core::job::{Create, Engine, Request};
///
/// let dir = tempfile::tempdir()?;
/// std::fs::write(dir.path().join("a.txt"), "hello")?;
/// let archive = dir.path().join("a.zip");
/// Engine::new()
///     .run(Request::Create(Create {
///         archive: archive.clone(),
///         sources: vec![dir.path().join("a.txt")],
///         format: None,
///         level: None,
///         overwrite: false,
///     }))
///     .into_outcome()?;
///
/// let index = ArchiveIndex::open(&archive)?;
/// let entry = index.entries().find(|entry| entry.name.ends_with("a.txt")).unwrap();
/// assert_eq!(entry.kind, EntryKind::File);
/// assert_eq!(entry.size, 5);
/// assert_eq!(entry.crc32, Some(0x3610a686));
/// # Ok::<(), Box<dyn std::error::Error>>(())
/// ```
#[derive(Debug)]
pub struct ArchiveIndex {
    path: PathBuf,
    format: Format,
    #[allow(dead_code)] // to notice a changed archive (BRW-2)
    identity: Identity,
    store: Store,
    #[allow(dead_code)] // for archive information (BRW-5)
    facts: Facts,
}

impl ArchiveIndex {
    /// Index the archive at `path`, on this thread. Cancel it through
    /// [`crate::cancel::scope`].
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        Self::open_with(path, &Progress::default())
    }

    /// [`open`](Self::open), reporting to `progress`: a `Scanning` phase
    /// and the bytes read so far.
    pub fn open_with(path: impl AsRef<Path>, progress: &Progress) -> Result<Self> {
        let path = path.as_ref();
        Self::build(path, progress).map_err(|error| error.in_archive(path))
    }

    fn build(path: &Path, progress: &Progress) -> Result<Self> {
        if path == Path::new("-") {
            return Err(Error::invalid_request(
                "browsing needs an archive file, not standard input",
            ));
        }
        let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        let identity = Identity::of(&file)?;
        progress.begin(Some(identity.len), Phase::Scanning);
        let mut prefix = [0u8; 8];
        // Read without moving the file's offset, which libarchive starts at.
        let read = file.read_at_most(&mut prefix, 0)?;
        if read == 0 {
            return Err(Error::new(ErrorKind::NotAnArchive, "the archive is empty"));
        }
        let detected = Format::detect(&prefix[..read]);
        let mut builder = Builder::default();
        let (format, facts) = match detected {
            Format::Tar(Filter::None) if looks_like_zip(&file, identity.len)? => (
                Format::Zip,
                scan_zip(&file, identity.len, &mut builder, progress)?,
            ),
            Format::Tar(filter) => {
                scan_tar(&file, filter, &mut builder, progress)?;
                (detected, Facts::default())
            }
            Format::Zip => (
                Format::Zip,
                scan_zip(&file, identity.len, &mut builder, progress)?,
            ),
            Format::SevenZip => (
                detected,
                scan_native(&file, Container::SevenZip, &mut builder, progress)?,
            ),
            Format::Rar => (
                detected,
                scan_native(&file, Container::Rar, &mut builder, progress)?,
            ),
        };
        progress.finish();
        let mut index = Self {
            path: path.to_owned(),
            format,
            identity,
            store: builder.finish(),
            facts,
        };
        if format == Format::Zip {
            index.read_zip_links(&file)?;
        }
        Ok(index)
    }

    /// The archive's path.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The archive's format.
    pub fn format(&self) -> Format {
        self.format
    }

    /// The number of entries.
    pub fn len(&self) -> usize {
        self.store.records.len()
    }

    /// Whether the archive has no entries.
    pub fn is_empty(&self) -> bool {
        self.store.records.is_empty()
    }

    /// The entry `id`, or None when there is no such entry.
    pub fn entry(&self, id: EntryId) -> Option<EntryInfo> {
        let record = self.store.records.get(id.0 as usize)?;
        Some(self.info(id, record))
    }

    /// Every entry, in archive order.
    pub fn entries(&self) -> impl ExactSizeIterator<Item = EntryInfo> + '_ {
        self.store
            .records
            .iter()
            .enumerate()
            .map(|(at, record)| self.info(EntryId(at as u32), record))
    }

    /// The heap memory the index holds, in bytes.
    pub fn memory_bytes(&self) -> usize {
        self.store.memory()
    }

    fn text(&self, bytes: &[u8], record: Option<&Record>) -> String {
        let _ = record;
        String::from_utf8_lossy(bytes).into_owned()
    }

    fn info(&self, id: EntryId, record: &Record) -> EntryInfo {
        let raw_name = self.store.name(record).to_vec();
        let time = |which| {
            record.time(which).map(|(seconds, nanoseconds)| Timestamp {
                seconds,
                nanoseconds,
            })
        };
        let owner = |id| {
            self.store
                .owner(id)
                .map(|name| String::from_utf8_lossy(name).into_owned())
        };
        EntryInfo {
            id,
            name: self.text(&raw_name, Some(record)),
            raw_name,
            kind: match record.kind {
                kind::FILE => EntryKind::File,
                kind::DIRECTORY => EntryKind::Directory,
                kind::SYMLINK => EntryKind::Symlink,
                kind::HARDLINK => EntryKind::Hardlink,
                _ => EntryKind::Other,
            },
            size: record.size,
            packed_size: record.has(flag::PACKED).then_some(record.packed),
            method: (record.method != store::NO_METHOD).then(|| Method::from_zip(record.method)),
            crc32: record.has(flag::CRC).then_some(record.crc),
            encrypted: record.has(flag::ENCRYPTED),
            mode: record.has(flag::MODE).then_some(record.mode),
            uid: record.has(flag::UID).then_some(record.uid),
            gid: record.has(flag::GID).then_some(record.gid),
            user: owner(record.user),
            group: owner(record.group),
            modified: time(Time::Modified),
            accessed: time(Time::Accessed),
            changed: time(Time::Changed),
            created: time(Time::Created),
            link_target: self
                .store
                .link(record)
                .map(|target| self.text(target, Some(record))),
            sparse: record.has(flag::SPARSE),
            comment: self
                .store
                .comments
                .get(&id.0)
                .map(|comment| self.text(comment, Some(record))),
        }
    }

    /// A ZIP stores a symlink's target as its contents: read them now, so
    /// that the index has every link target.
    fn read_zip_links(&mut self, file: &File) -> Result<()> {
        let links: Vec<usize> = (0..self.store.records.len())
            .filter(|&at| {
                let record = &self.store.records[at];
                record.kind == kind::SYMLINK && !record.has(flag::ENCRYPTED)
            })
            .collect();
        let mut input = BufReader::new(file);
        for at in links {
            let record = self.store.records[at];
            if record.size > 64 * 1024 {
                continue;
            }
            let start = zip::data_start(&mut input, &record)?;
            input.seek(SeekFrom::Start(start))?;
            let Some(decoder) = zip::decoder(Box::new(&mut input), &record)? else {
                continue;
            };
            let mut target = Vec::new();
            zip::Checked::new(decoder, &record)
                .read_to_end(&mut target)
                .map_err(|error| {
                    let name = std::ffi::OsStr::from_bytes(self.store.name(&record));
                    Error::from(error).at_member(Path::new(name))
                })?;
            let mut updated = record;
            self.store.set_link(&mut updated, &target)?;
            self.store.records[at] = updated;
        }
        Ok(())
    }
}

/// A name without the trailing `/` some formats give directories.
fn trim_slash(name: &[u8]) -> &[u8] {
    match name {
        [rest @ .., b'/'] if !rest.is_empty() => rest,
        name => name,
    }
}

/// Whether a file that is not recognizably anything else is a ZIP with a
/// prefix, such as a self-extracting executable.
fn looks_like_zip(file: &File, len: u64) -> Result<bool> {
    let mut start = [0u8; 4];
    let read = file.read_at_most(&mut start, 0)?;
    let executable = start[..read].starts_with(b"MZ") || start[..read].starts_with(b"\x7fELF");
    if !executable || len < 22 {
        return Ok(false);
    }
    let mut end = [0u8; 22];
    file.read_at_most(&mut end, len - 22)?;
    Ok(end[..4] == [0x50, 0x4b, 0x05, 0x06] || {
        // A comment moves the end record; look for it in the last 64 KiB.
        let tail_len = len.min(65_557);
        let mut tail = vec![0u8; tail_len as usize];
        let read = file.read_at_most(&mut tail, len - tail_len)?;
        tail[..read]
            .windows(4)
            .any(|window| window == [0x50, 0x4b, 0x05, 0x06])
    })
}

trait ReadAt {
    fn read_at_most(self, buf: &mut [u8], offset: u64) -> std::io::Result<usize>;
}

impl ReadAt for &File {
    fn read_at_most(self, buf: &mut [u8], offset: u64) -> std::io::Result<usize> {
        use std::os::unix::fs::FileExt;
        let mut done = 0;
        while done < buf.len() {
            match self.read_at(&mut buf[done..], offset + done as u64) {
                Ok(0) => break,
                Ok(n) => done += n,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(done)
    }
}

fn scan_zip(file: &File, len: u64, builder: &mut Builder, progress: &Progress) -> Result<Facts> {
    let mut input = file;
    let facts = zip::scan(&mut input, len, builder, |read| {
        progress.external_input(read.min(len));
    })?;
    Ok(Facts {
        comment: (!facts.comment.is_empty()).then_some(facts.comment),
        creator: facts.made_by.map(zip::creator),
        encrypted_headers: facts.encrypted_directory,
        format_name: None,
    })
}

fn scan_tar(file: &File, filter: Filter, builder: &mut Builder, progress: &Progress) -> Result<()> {
    let mut input = BufReader::with_capacity(64 * 1024, file);
    input.seek(SeekFrom::Start(0))?;
    let seek = |input: &mut BufReader<&File>, to: u64| input.seek(SeekFrom::Start(to)).map(drop);
    let mut add = |entry: &crate::entry::Entry,
                   header: &::tar::Header,
                   pax: &tar_reader::Pax,
                   span: tar_reader::MemberSpan|
     -> Result<()> {
        let ty = header.entry_type();
        if ty == ::tar::EntryType::XGlobalHeader || ty.as_byte() == b'V' {
            return Ok(());
        }
        let (kind, link) = match &entry.kind {
            Kind::File => (kind::FILE, None),
            Kind::Directory => (kind::DIRECTORY, None),
            Kind::Symlink(target) => (kind::SYMLINK, Some(target)),
            Kind::Hardlink(target) => (kind::HARDLINK, Some(target)),
            Kind::Unsupported => (kind::OTHER, None),
        };
        let mut record = builder.record(trim_slash(entry.path.as_os_str().as_bytes()), kind)?;
        if let Some(target) = link {
            builder.link(&mut record, target.as_os_str().as_bytes())?;
        }
        record.size = if matches!(entry.kind, Kind::File) {
            entry.size
        } else {
            0
        };
        record.flags |= flag::SIZE;
        record.header = span.start;
        record.data = span.data;
        if span.sparse {
            record.flags |= flag::SPARSE;
        } else if filter == Filter::None && matches!(entry.kind, Kind::File) {
            record.flags |= flag::DIRECT;
        }
        if let Ok(mode) = header.mode() {
            record.mode = mode & 0o7777;
            record.flags |= flag::MODE;
        }
        let number = |key: &[u8]| {
            pax.get(key)
                .and_then(|value| std::str::from_utf8(value).ok()?.parse::<u64>().ok())
        };
        if let Some(uid) = number(b"uid").or_else(|| header.uid().ok()) {
            if let Ok(uid) = u32::try_from(uid) {
                record.uid = uid;
                record.flags |= flag::UID;
            }
        }
        if let Some(gid) = number(b"gid").or_else(|| header.gid().ok()) {
            if let Ok(gid) = u32::try_from(gid) {
                record.gid = gid;
                record.flags |= flag::GID;
            }
        }
        if let Some(user) = pax.get(b"uname").or_else(|| header.username_bytes()) {
            record.user = builder.owner(user);
        }
        if let Some(group) = pax.get(b"gname").or_else(|| header.groupname_bytes()) {
            record.group = builder.owner(group);
        }
        if let Some(mtime) = entry.mtime {
            record.set_time(Time::Modified, mtime.unix_seconds(), mtime.nanoseconds());
        }
        let gnu = header.as_gnu();
        for (which, key, old) in [
            (
                Time::Accessed,
                &b"atime"[..],
                gnu.and_then(|gnu| gnu.atime().ok()),
            ),
            (
                Time::Changed,
                b"ctime",
                gnu.and_then(|gnu| gnu.ctime().ok()),
            ),
            (Time::Created, b"LIBARCHIVE.creationtime", None),
        ] {
            let pax_time = pax
                .get(key)
                .and_then(|value| tar_reader::parse_time(value).ok());
            if let Some(time) = pax_time {
                record.set_time(which, time.unix_seconds(), time.nanoseconds());
            } else if let Some(seconds) = old.filter(|&seconds| seconds != 0) {
                record.set_time(which, seconds as i64, 0);
            }
        }
        if let Some(comment) = pax.get(b"comment") {
            builder.comment(&mut record, comment);
        }
        builder.push(record)?;
        progress.external_input(span.start);
        Ok(())
    };
    let result = if filter == Filter::None {
        tar_reader::scan_members(input, Some(&seek), &mut add)
    } else {
        // Offsets are then positions in the decoded stream.
        let decoded = filter.reader(progress.reader(input))?;
        tar_reader::scan_members(decoded, None, &mut add)
    };
    result.map_err(|error| {
        if filter != Filter::None && *error.kind() == ErrorKind::NotAnArchive {
            error.with_kind(ErrorKind::Corrupt {
                entry: None,
                offset: None,
            })
        } else {
            error
        }
    })
}

#[cfg(feature = "libarchive")]
fn scan_native(
    file: &File,
    container: Container,
    builder: &mut Builder,
    progress: &Progress,
) -> Result<Facts> {
    let mut encrypted_headers = false;
    let facts = crate::native::scan(file, container, |scanned| {
        let (kind, link) = match &scanned.kind {
            Kind::File => (kind::FILE, None),
            Kind::Directory => (kind::DIRECTORY, None),
            Kind::Symlink(target) => (kind::SYMLINK, Some(target)),
            Kind::Hardlink(target) => (kind::HARDLINK, Some(target)),
            Kind::Unsupported => (kind::OTHER, None),
        };
        let mut record = builder.record(trim_slash(scanned.name), kind)?;
        record.flags |= flag::UTF8;
        if let Some(target) = link {
            builder.link(&mut record, target.as_os_str().as_bytes())?;
        }
        if let Some(size) = scanned.size {
            record.size = size;
            record.flags |= flag::SIZE;
        }
        record.mode = scanned.mode & 0o7777;
        record.flags |= flag::MODE;
        if let Some(uid) = scanned.uid {
            record.uid = uid;
            record.flags |= flag::UID;
        }
        if let Some(gid) = scanned.gid {
            record.gid = gid;
            record.flags |= flag::GID;
        }
        if let Some(user) = scanned.user {
            record.user = builder.owner(user);
        }
        if let Some(group) = scanned.group {
            record.group = builder.owner(group);
        }
        for (slot, time) in scanned.times.iter().enumerate() {
            if let Some((seconds, nanos)) = time {
                let which = [Time::Modified, Time::Accessed, Time::Changed, Time::Created][slot];
                record.set_time(which, *seconds, *nanos);
            }
        }
        if scanned.encrypted {
            record.flags |= flag::ENCRYPTED;
        }
        encrypted_headers |= scanned.encrypted_metadata;
        if scanned.sparse {
            record.flags |= flag::SPARSE;
        }
        builder.push(record)?;
        let mut handle = file;
        if let Ok(position) = handle.stream_position() {
            progress.external_input(position);
        }
        Ok(())
    })?;
    Ok(Facts {
        encrypted_headers,
        format_name: facts.format_name,
        ..Facts::default()
    })
}

#[cfg(not(feature = "libarchive"))]
fn scan_native(_: &File, _: Container, _: &mut Builder, _: &Progress) -> Result<Facts> {
    crate::error::fail!(
        ErrorKind::UnsupportedFormat,
        "7z and RAR need libarchive, and this build has the libarchive feature turned off"
    )
}
