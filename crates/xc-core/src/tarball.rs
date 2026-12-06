pub mod input;
mod metadata;
mod pax_options;
pub(crate) mod reader;
mod source;
mod sparse;
pub mod volume;
mod wire;
pub use metadata::archive_owner;
pub use metadata::{Account, AccountRange, Attributes, CreateMetadata, Mode, NameKind};
pub use pax_options::PaxOptions;
pub use reader::{
    IndexedMember, ReadEvent, filter_records, header_timestamp, index_file, index_records,
    index_stream, index_volumes, parse_time,
};
pub use reader::{Pax, Payload};
pub use sparse::{HoleDetection, SparseOptions};
pub use volume::Label as ArchiveLabel;
pub use wire::{FilterEvent, FilterIo};

use crate::ErrorKind;
use crate::entry::{Entry, Kind, Source, SourceFailure};
use crate::error::{Context, Result, ensure, require};
use crate::progress::Progress;
use std::borrow::Borrow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use tar::{Builder, EntryType, Header};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Style {
    #[default]
    Gnu,
    Ustar,
    Pax,
    V7,
}

impl Style {
    /// Can write PAX attributes, including Linux xattrs and POSIX ACLs.
    pub const fn has_pax_attributes(self) -> bool {
        matches!(self, Self::Pax)
    }

    /// Can write the GNU extensions used for sparse and incremental archives.
    pub const fn has_gnu_extensions(self) -> bool {
        matches!(self, Self::Gnu | Self::Pax)
    }
}

type Inode = (u64, u64);

pub fn has_modern_tar_header(prefix: &[u8]) -> bool {
    let Some(block) = prefix.get(..512) else {
        return false;
    };
    let signature = &block[257..];
    (signature.starts_with(b"ustar\0") || signature.starts_with(b"ustar  \0"))
        && reader::header_checksum(Header::from_byte_slice(block)).is_ok()
}

fn inode(source: &Source) -> Option<Inode> {
    (matches!(source.entry.kind, Kind::File)
        && (source.metadata.nlink() > 1 || source.follow_symlinks))
        .then(|| (source.metadata.dev(), source.metadata.ino()))
}

pub fn total(sources: &[Source]) -> Result<u64> {
    let mut linked = HashSet::new();
    sources
        .iter()
        .filter(|source| inode(source).is_none_or(|key| linked.insert(key)))
        .try_fold(0u64, |sum, source| {
            sum.checked_add(source.entry.size)
                .ok_or_else(crate::error::input_size_overflow)
        })
}

pub fn create(
    output: &mut dyn Write,
    sources: &[Source],
    style: Style,
    progress: &Progress,
    verbose: Option<&mut HeaderVisitor<'_>>,
    record_size: Option<usize>,
) -> Result<()> {
    create_with(
        output,
        sources,
        progress,
        verbose,
        CreateSettings {
            style,
            record_size,
            metadata: &CreateMetadata::default(),
            dumpdirs: None,
            names: NameWriting::default(),
            metadata_error: None,
            read_failure: None,
            completed_source: None,
            label: None,
        },
    )
}

pub struct CreateSettings<'a> {
    pub style: Style,
    pub record_size: Option<usize>,
    pub metadata: &'a CreateMetadata,
    pub dumpdirs: Option<&'a BTreeMap<PathBuf, Vec<u8>>>,
    pub names: NameWriting<'a>,
    pub metadata_error: Option<&'a mut dyn FnMut(&AccountRange)>,
    /// Report a recoverable source failure. Without a reporter, a source
    /// failure aborts the writer, as required by xc's publication policy.
    pub read_failure: Option<&'a mut SourceReporter<'a>>,
    /// Reports the source index after its member has been stored successfully.
    pub completed_source: Option<&'a mut dyn FnMut(usize)>,
    pub label: Option<&'a ArchiveLabel>,
}

#[derive(Clone, Copy)]
pub enum ArchiveName {
    Member,
    Hardlink,
    Symlink,
}

pub type NameMapper<'a> = dyn Fn(&Path, ArchiveName) -> Result<PathBuf> + 'a;

#[derive(Default)]
pub struct NameWriting<'a> {
    pub map: Option<&'a NameMapper<'a>>,
    pub show_stored: bool,
}

impl NameWriting<'_> {
    fn map<'a>(&self, path: &'a Path, name: ArchiveName) -> Result<std::borrow::Cow<'a, Path>> {
        self.map.map_or_else(
            || Ok(std::borrow::Cow::Borrowed(path)),
            |map| map(path, name).map(std::borrow::Cow::Owned),
        )
    }
}

pub fn create_with(
    output: &mut dyn Write,
    sources: &[Source],
    progress: &Progress,
    verbose: Option<&mut HeaderVisitor<'_>>,
    settings: CreateSettings<'_>,
) -> Result<()> {
    create_tracked(output, sources, progress, verbose, settings, None)
}

pub fn create_tracked(
    output: &mut dyn Write,
    sources: &[Source],
    progress: &Progress,
    verbose: Option<&mut HeaderVisitor<'_>>,
    settings: CreateSettings<'_>,
    tracking: Option<&volume::Tracking>,
) -> Result<()> {
    create_streaming(
        output,
        sources.iter().map(Ok),
        progress,
        verbose,
        settings,
        tracking,
    )
}

pub fn create_streaming<S: Borrow<Source>>(
    output: &mut dyn Write,
    sources: impl IntoIterator<Item = Result<S>>,
    progress: &Progress,
    mut verbose: Option<&mut HeaderVisitor<'_>>,
    settings: CreateSettings<'_>,
    tracking: Option<&volume::Tracking>,
) -> Result<()> {
    let CreateSettings {
        style,
        record_size,
        metadata,
        dumpdirs,
        names,
        mut metadata_error,
        mut read_failure,
        mut completed_source,
        label,
    } = settings;
    let mut output = Meter {
        inner: output,
        written: 0,
    };
    if style == Style::Pax || label.is_some() && style == Style::Gnu {
        output.write_all(&volume::encode(None, style, 1, label, &metadata.pax)?)?;
    }
    let mut archive = Builder::new(&mut output);
    let mut links: HashMap<Inode, (PathBuf, bool)> = HashMap::new();
    for (index, source) in sources.into_iter().enumerate() {
        crate::check_interrupt()?;
        let source = source?;
        let source = source.borrow();
        let entry = &source.entry;
        let block_at = |bytes: u64| {
            bytes.saturating_add(tracking.map_or(0, volume::Tracking::write_overhead))
                / volume::BLOCK
        };
        let member_start = archive.get_mut().written;
        let mut report_block = block_at(member_start);
        let mut header = match style {
            Style::Gnu => Header::new_gnu(),
            Style::Ustar | Style::Pax => Header::new_ustar(),
            Style::V7 => Header::new_old(),
        };
        header.set_metadata(&source.metadata);
        let mut pax = Vec::new();
        let listing = match metadata.write_header(
            &mut header,
            style == Style::Gnu,
            style == Style::Pax,
            source,
            &mut pax,
        ) {
            Ok(listing) => listing,
            Err(error) => {
                let Some(report) = metadata_error.as_deref_mut() else {
                    return Err(anyhow::Error::new(error).into());
                };
                report(&error);
                continue;
            }
        };
        let inode_key = (!metadata.hard_dereference)
            .then(|| inode(source))
            .flatten();
        let primary = inode_key.and_then(|key| links.get(&key));
        let mut kind = primary.map_or_else(
            || entry.kind.clone(),
            |(target, _)| Kind::Hardlink(target.clone()),
        );
        let mut source_intact = primary.is_none_or(|(_, intact)| *intact);
        // Open before emitting any extension or header for this member.
        // GNU tar checks regular aliases too, except for readable empty
        // files, which need no descriptor to store.
        let recover = read_failure.is_some();
        let may_skip_empty = recover && entry.size == 0 && entry.mode & 0o444 == 0o444;
        let mut file = if !may_skip_empty
            && (matches!(kind, Kind::File) || recover && matches!(entry.kind, Kind::File))
        {
            match source.open_for_tar(&metadata.atime) {
                Ok(input) => matches!(kind, Kind::File).then_some(input),
                Err(failure) => {
                    report_source_failure(&mut read_failure, source, failure)?;
                    continue;
                }
            }
        } else {
            None
        };
        match &mut kind {
            Kind::Hardlink(target) if names.map.is_some() => {
                *target = names.map(target, ArchiveName::Hardlink)?.into_owned();
            }
            Kind::Symlink(target) if names.map.is_some() => {
                *target = names.map(target, ArchiveName::Symlink)?.into_owned();
            }
            _ => {}
        }
        let directory = matches!(kind, Kind::Directory);
        let dumpdir = dumpdirs
            .filter(|_| directory)
            .and_then(|map| map.get(&entry.path));
        let gnu_dumpdir = dumpdir.filter(|_| style == Style::Gnu);
        require!(
            gnu_dumpdir.is_none_or(|data| data.len() as u64 <= reader::MAX_EXTENSION),
            ErrorKind::LimitExceeded {
                limit: "GNU dumpdir size".into()
            },
            "GNU dumpdir exceeds 16 MiB"
        );
        let archive_path = names.map(&entry.path, ArchiveName::Member)?;
        let mut path = archive_path.as_os_str().as_encoded_bytes().to_vec();
        if directory && !path.ends_with(b"/") {
            path.push(b'/');
        }
        let (entry_type, link) = match &kind {
            Kind::File => (EntryType::Regular, None),
            Kind::Directory if gnu_dumpdir.is_some() => (EntryType::new(b'D'), None),
            Kind::Directory => (EntryType::Directory, None),
            Kind::Symlink(target) => (EntryType::Symlink, Some(target.as_os_str())),
            Kind::Hardlink(target) => (EntryType::Link, Some(target.as_os_str())),
            Kind::Unsupported => unreachable!(),
        };
        let size = if matches!(kind, Kind::File) {
            entry.size
        } else {
            gnu_dumpdir.map_or(0, |data| data.len() as u64)
        };
        header.set_size(size);
        header.set_entry_type(entry_type);
        let path_value = Path::new(OsStr::from_bytes(&path));
        if let Some(data) = dumpdir.filter(|_| style == Style::Pax) {
            pax.push((b"GNU.dumpdir".to_vec(), data.clone()));
        }
        // Discover sparse payloads before publishing any name records too.
        let sparse = match &mut file {
            Some((file, _)) if style.has_gnu_extensions() => {
                match metadata.sparse.discover(file, size) {
                    Ok(sparse) => sparse,
                    Err(error) => {
                        if !recover {
                            return Err(error);
                        }
                        crate::check_interrupt()?;
                        let io_error = error
                            .into_anyhow()
                            .downcast::<io::Error>()
                            .unwrap_or_else(io::Error::other);
                        report_source_failure(
                            &mut read_failure,
                            source,
                            SourceFailure::Read {
                                error: io_error,
                                offset: 0,
                                requested: 0,
                            },
                        )?;
                        continue;
                    }
                }
            }
            _ => None,
        };
        // GNU chooses a symlink's verbose position after its long target
        // record, but before an extension for the member name itself.
        if style == Style::Gnu {
            if let Kind::Symlink(target) = &kind {
                let target = target.as_os_str().as_bytes();
                if target.len() > 100 {
                    long_field(&mut archive, target, EntryType::GNULongLink)?;
                    report_block = block_at(archive.get_mut().written);
                }
            }
        }
        let name_result = if style == Style::Pax && (path.len() > 100 || !path.is_ascii()) {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "archive member name needs a PAX record",
            ))
        } else {
            set_name(&mut header, path_value, style)
        };
        if name_result.is_err() {
            match style {
                Style::Gnu => long_field(&mut archive, &path, EntryType::GNULongName)?,
                Style::Pax => pax.push((b"path".to_vec(), path.clone())),
                _ => name_result?,
            }
            let len = path.len().min(100);
            header.as_old_mut().name[..len].copy_from_slice(&path[..len]);
        }
        if let Some(link) = link {
            let bytes = link.as_encoded_bytes();
            let link_result = if style == Style::Pax && (bytes.len() > 100 || !bytes.is_ascii()) {
                Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "archive link name needs a PAX record",
                ))
            } else {
                header.set_link_name_literal(bytes)
            };
            if let Err(e) = link_result {
                match style {
                    Style::Gnu if matches!(kind, Kind::Symlink(_)) => {}
                    Style::Gnu => long_field(&mut archive, bytes, EntryType::GNULongLink)?,
                    Style::Pax => pax.push((b"linkpath".to_vec(), bytes.to_vec())),
                    _ => return Err(e.into()),
                }
                let len = bytes.len().min(100);
                header.as_old_mut().linkname[..len].copy_from_slice(&bytes[..len]);
            }
        }
        if style == Style::Pax && !matches!(kind, Kind::Hardlink(_)) {
            metadata
                .attributes
                .gather(
                    source,
                    file.as_ref().map(|(file, _)| file),
                    metadata.numeric_owner,
                    &mut pax,
                )
                .with_context(|| format!("reading metadata for {}", source.disk.display()))?;
        }
        let prefix = sparse
            .as_ref()
            .map(|map| map.prepare(&mut header, style, &metadata.sparse, &path, &mut pax))
            .transpose()?;
        let mut display_pax = if verbose.is_some() {
            Pax::from_fields(pax.clone())
        } else {
            Pax::default()
        };
        let tracks_body = matches!(kind, Kind::File) || gnu_dumpdir.is_some();
        let mut recorded_path = None;
        let local_pax = if style == Style::Pax {
            let pax = metadata.pax.create_local(pax);
            if let Some(tracking) = tracking.filter(|_| tracks_body) {
                recorded_path = pax
                    .member_path()
                    .map(|name| Path::new(OsStr::from_bytes(name)))
                    .or_else(|| {
                        metadata
                            .pax
                            .global_path(label.is_some(), tracking.initial_volume())
                    })
                    .map(Path::to_owned);
                if sparse.is_none() {
                    tracking.start_pax_header(
                        recorded_path.as_deref().unwrap_or(&archive_path),
                        header.entry_size()?,
                    );
                }
            }
            let time = metadata
                .time
                .map_or(source.metadata.mtime(), |stamp| stamp.unix_seconds());
            Some((pax, time))
        } else {
            None
        };
        if tracking.is_some() {
            // GNU captures the ordinal before asking for the next header
            // block, but announces the member after that request and before
            // writing its local PAX extension.
            archive.get_mut().flush()?;
        }
        header.set_cksum();
        if let Some(visit) = verbose.as_deref_mut() {
            display_pax.extend_fields(listing);
            let displayed = Entry {
                path: if names.show_stored {
                    archive_path.as_ref().to_owned()
                } else {
                    entry.path.clone()
                },
                size,
                kind: kind.clone(),
                mode: header.mode()?,
                mtime: Some(metadata.effective_time(source)),
            };
            visit(&displayed, &header, &display_pax, report_block)?;
        }
        if let Some((pax, time)) = local_pax {
            append_pax(&mut archive, &pax, &metadata.pax, &entry.path, time)?;
        }
        if let Some(tracking) = tracking.filter(|_| tracks_body) {
            let start = archive
                .get_mut()
                .written
                .checked_add(volume::BLOCK)
                .context("archive position overflow")?;
            let name = if gnu_dumpdir.is_some() {
                path_value
            } else {
                recorded_path.as_deref().unwrap_or(&archive_path)
            };
            if let Some(prefix) = &prefix {
                let map_len = prefix.len() as u64;
                let data_start = start
                    .checked_add(map_len)
                    .context("sparse map offset overflow")?;
                let stored = header.entry_size()?;
                let data_len = if style == Style::Gnu {
                    stored
                } else {
                    stored - map_len
                };
                tracking.write_sparse_body(
                    name,
                    volume::SparseRange {
                        map_start: start,
                        data_start,
                        data_len,
                        logical_len: size,
                        inline_map: style == Style::Pax && map_len != 0,
                    },
                );
            } else {
                tracking.write_body(name, member_start, start, header.entry_size()?);
            }
        }
        if let Some((mut file, opened)) = file.take() {
            let is_sparse = sparse.is_some();
            let failure = if let Some((sparse, prefix)) = sparse.zip(prefix) {
                progress.phase(crate::progress::Phase::WritingSparseMember);
                let stored = header
                    .entry_size()?
                    .checked_add(if header.entry_type() == EntryType::GNUSparse {
                        prefix.len() as u64
                    } else {
                        0
                    })
                    .context("sparse archive size overflow")?;
                let data = prefix.as_slice().chain(sparse.read_from(&mut file));
                match append_source(&mut archive, &header, data, stored, recover)? {
                    Some(SourceFailure::Read { error, offset, .. })
                        if error.kind() == io::ErrorKind::UnexpectedEof =>
                    {
                        let logical_loss = opened
                            .len()
                            .saturating_sub(file.metadata().map_or(opened.len(), |m| m.len()));
                        let missing = if logical_loss == 0 {
                            stored - offset
                        } else {
                            logical_loss
                        };
                        Some(SourceFailure::Shrunk(missing))
                    }
                    outcome => outcome,
                }
            } else {
                progress.file(&entry.path, Some(size));
                append_source(
                    &mut archive,
                    &header,
                    progress.reader(&mut file),
                    size,
                    recover,
                )?
            };
            match failure.or_else(|| {
                source
                    .finish_tar_read(&file, &opened, &metadata.atime)
                    .err()
            }) {
                Some(failure) => {
                    report_source_failure(&mut read_failure, source, failure)?;
                    source_intact = false;
                }
                None if !is_sparse => progress.file_done(),
                None => {}
            }
        } else if let Some(data) = gnu_dumpdir {
            archive.append(&header, data.as_slice())?;
        } else {
            archive.append(&header, io::empty())?;
        }
        if let Some(tracking) = tracking {
            tracking.clear();
        }
        if let Some(key) = inode_key {
            links
                .entry(key)
                .or_insert_with(|| (entry.path.clone(), source_intact));
        }
        if let Some(completed) = completed_source.as_deref_mut().filter(|_| source_intact) {
            completed(index);
        }
    }
    progress.phase(crate::progress::Phase::FinalizingArchive);
    archive.finish()?;
    drop(archive);
    if let Some(record) = record_size {
        let remaining = (record - (output.written % record as u64) as usize) % record;
        let mut zeros = io::repeat(0).take(remaining as u64);
        crate::copy(&mut zeros, &mut output)?;
    }
    Ok(())
}

pub type HeaderVisitor<'a> = dyn FnMut(&Entry, &Header, &Pax, u64) -> Result<()> + 'a;
pub type SourceReporter<'a> = dyn FnMut(&Source, SourceFailure) -> Result<()> + 'a;

fn report_source_failure(
    reporter: &mut Option<&mut SourceReporter<'_>>,
    source: &Source,
    failure: SourceFailure,
) -> Result<()> {
    match reporter {
        Some(reporter) => reporter(source, failure),
        None => Err(failure.strict_error(source)),
    }
}

fn append_source(
    archive: &mut Builder<impl Write>,
    header: &Header,
    reader: impl Read,
    size: u64,
    recover: bool,
) -> Result<Option<SourceFailure>> {
    if recover {
        let mut data = source::Complete::new(reader, size);
        archive.append(header, &mut data)?;
        Ok(data.failure)
    } else {
        let mut data = reader.take(size);
        archive.append(header, &mut data)?;
        Ok((data.limit() != 0).then(|| SourceFailure::Shrunk(data.limit())))
    }
}

use std::os::unix::ffi::OsStrExt;

fn set_name(header: &mut Header, path: &Path, style: Style) -> io::Result<()> {
    let bytes = path.as_os_str().as_encoded_bytes();
    if bytes.len() <= 100 {
        header.as_old_mut().name[..bytes.len()].copy_from_slice(bytes);
        return Ok(());
    }
    if matches!(style, Style::Ustar | Style::Pax) {
        // USTAR stores the path literally in two fields. Do not pass it
        // through Path components: xct -P can include a root or "..".
        let ustar = header.as_ustar_mut().expect("USTAR layout");
        let split = (1..bytes.len().min(ustar.prefix.len() + 1))
            .rev()
            .find(|&i| bytes[i] == b'/' && (1..=ustar.name.len()).contains(&(bytes.len() - i - 1)))
            .ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::Unsupported,
                    "archive member name is too long",
                )
            })?;
        ustar.prefix[..split].copy_from_slice(&bytes[..split]);
        let name = &bytes[split + 1..];
        ustar.name[..name.len()].copy_from_slice(name);
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "archive member name is too long",
        ))
    }
}

fn long_field(
    archive: &mut Builder<&mut Meter<'_>>,
    bytes: &[u8],
    kind: EntryType,
) -> io::Result<()> {
    let mut header = Header::new_gnu();
    header.set_path("././@LongLink")?;
    header.set_entry_type(kind);
    header.set_size(bytes.len() as u64 + 1);
    header.set_mode(0o644);
    header.set_cksum();
    archive.append(&header, bytes.chain(&[0][..]))
}

fn append_pax<W: Write>(
    archive: &mut Builder<W>,
    pax: &Pax,
    options: &PaxOptions,
    source: &Path,
    mtime: i64,
) -> Result<()> {
    let payload = pax_bytes(pax)?;
    if payload.is_empty() {
        return Ok(());
    }
    let name = options.header_name(Some(source), 0);
    let time = options.header_time(true, (mtime.max(0) as u64).min(0o77777777777));
    let header = pax_header(EntryType::XHeader, &name, payload.len(), time);
    archive.append(&header, payload.as_slice())?;
    Ok(())
}

fn pax_header(kind: EntryType, name: &[u8], length: usize, mtime: u64) -> Header {
    let mut header = Header::new_ustar();
    let width = name.len().min(header.as_old().name.len());
    header.as_old_mut().name[..width].copy_from_slice(&name[..width]);
    header.set_entry_type(kind);
    header.set_mode(0o644);
    header.set_uid(0);
    header.set_gid(0);
    header.set_size(length as u64);
    header.set_mtime(mtime.min(0o77777777777));
    header.set_cksum();
    header
}

fn pax_bytes(pax: &Pax) -> Result<Vec<u8>> {
    let mut payload = Vec::new();
    for (key, value) in pax.records() {
        ensure!(
            !key.is_empty() && !key.iter().any(|b| matches!(b, 0 | b'=' | b'\n')),
            "invalid PAX key"
        );
        let body = key
            .len()
            .checked_add(value.len())
            .and_then(|size| size.checked_add(3))
            .context("PAX record size overflow")?;
        let mut digits = 1;
        let size = loop {
            let size = body
                .checked_add(digits)
                .context("PAX record size overflow")?;
            let width = size.ilog10() as usize + 1;
            if width == digits {
                break size;
            }
            digits = width;
        };
        ensure!(
            payload
                .len()
                .checked_add(size)
                .is_some_and(|n| n as u64 <= reader::MAX_EXTENSION),
            "tar metadata header exceeds 16 MiB"
        );
        write!(&mut payload, "{size} ")?;
        payload.extend_from_slice(key);
        payload.push(b'=');
        payload.extend_from_slice(value);
        payload.push(b'\n');
    }
    Ok(payload)
}

struct Meter<'a> {
    inner: &'a mut dyn Write,
    written: u64,
}

impl Write for Meter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(bytes)?;
        self.written += n as u64;
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

pub fn visit(
    input: impl Read,
    visit: impl FnMut(&Entry, &Header, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    visit_with(input, false, visit)
}

pub fn visit_with(
    input: impl Read,
    ignore_zeros: bool,
    mut visit: impl FnMut(&Entry, &Header, &mut dyn Read) -> Result<()>,
) -> Result<()> {
    visit_metadata(input, ignore_zeros, |entry, header, _, data| {
        visit(entry, header, data)
    })
}

pub fn visit_metadata(
    input: impl Read,
    ignore_zeros: bool,
    visit: impl FnMut(&Entry, &Header, &Pax, &mut Payload<'_>) -> Result<()>,
) -> Result<()> {
    reader::visit_metadata(
        input::Stream(input),
        ReadOptions {
            ignore_zeros,
            ..ReadOptions::default()
        },
        || {},
        visit,
    )
}

#[derive(Default)]
pub struct ReadOptions<'a> {
    pub ignore_zeros: bool,
    pub first_end_block: bool,
    pub guard_label: bool,
    pub tracking: Option<&'a volume::Tracking>,
    pub pax: Option<&'a PaxOptions>,
    pub events: Option<&'a ReadEvents<'a>>,
    pub recover_headers: bool,
    pub stop: Option<&'a std::cell::Cell<bool>>,
}

pub type ReadEvents<'a> = dyn for<'event> Fn(ReadEvent<'event>) -> Result<()> + 'a;

pub fn visit_options(
    input: impl input::Input,
    settings: ReadOptions<'_>,
    before_drain: impl FnOnce(),
    visit: impl FnMut(&Entry, &Header, &Pax, &mut Payload<'_>) -> Result<()>,
) -> Result<()> {
    reader::visit_metadata(input, settings, before_drain, visit)
}

pub fn source_roots(paths: impl IntoIterator<Item = PathBuf>) -> Result<Vec<(PathBuf, PathBuf)>> {
    paths
        .into_iter()
        .map(|disk| {
            let member = crate::entry::member_name(&disk)?;
            Ok((disk, member))
        })
        .collect()
}
