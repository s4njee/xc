//! Structured listings.
//!
//! `xc list` prints lines; a browser needs rows. [`Entry`] is the row: one
//! member of an archive with every field the containers can be made to agree
//! on, and `None` wherever a container simply does not carry one.
//!
//! `None` is load-bearing. A tar member has no packed size, because tar has no
//! per-member compression — a `0` there would be a lie, and a `—` in the
//! inspector is the truth. Every field below is `Option` for exactly that
//! reason, and the per-container notes say which are absent and why.

use super::error::EngineError;
use crate::archive::open::{self, Opened};
use crate::archive::sanitize;
use crate::error::Error;
use crate::password::Secret;
use serde::Serialize;
use std::io::Read;
use std::path::{Path, PathBuf};

/// One member of an archive.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entry {
    /// The member's path inside the archive, normalized: forward slashes, no
    /// leading `./`, no `..`, and never absolute. This is the same
    /// normalization extraction applies, so a path shown here is a path that
    /// will be written.
    pub path: PathBuf,
    pub is_dir: bool,
    /// A symlink or a hard link. Containers that cannot represent links (7z as
    /// xc writes it) never report one.
    pub is_link: bool,
    /// Where the link points, when the container records it.
    pub link_target: Option<String>,
    /// Uncompressed size. Zero for directories and links.
    pub size: u64,
    /// Bytes this member occupies inside the archive. `None` for tar, whose
    /// compression is of the whole stream rather than of members.
    pub packed: Option<u64>,
    /// Seconds since the Unix epoch.
    pub mtime: Option<i64>,
    /// POSIX mode bits, where the container stores them.
    pub mode: Option<u32>,
    pub crc32: Option<u32>,
    /// The per-member compression method, as the container names it.
    pub method: Option<String>,
    pub encrypted: bool,
}

impl Entry {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            is_dir: false,
            is_link: false,
            link_target: None,
            size: 0,
            packed: None,
            mtime: None,
            mode: None,
            crc32: None,
            method: None,
            encrypted: false,
        }
    }
}

/// List an archive's members.
///
/// One pass, no extraction. tar is a streaming format so the whole archive is
/// decompressed to reach the last header — that is inherent, not an oversight —
/// while 7z, ZIP and RAR read only their directories.
pub fn list(archive: &Path, password: Option<&Secret>) -> Result<Vec<Entry>, EngineError> {
    list_inner(archive, password).map_err(EngineError::from)
}

fn list_inner(archive: &Path, password: Option<&Secret>) -> Result<Vec<Entry>, Error> {
    let (format, opened) = open::open(archive, None)?;
    let mut entries = Vec::new();
    match opened {
        Opened::Tar(reader, _volume) => collect_tar(reader, &mut entries)?,
        Opened::Raw(mut reader, _volume) => {
            // A raw stream is one anonymous file. The name xc would give it on
            // extraction is the archive's own, with the codec suffix removed,
            // so that is the name a browser should show.
            let size = std::io::copy(&mut reader, &mut std::io::sink())
                .map_err(|e| Error::corrupt(format!("{}: {e}", archive.display())))?;
            let mut entry = Entry::new(raw_member_name(archive));
            entry.size = size;
            entry.packed = std::fs::metadata(archive).ok().map(|meta| meta.len());
            entry.method = Some(format.codec.as_str().to_string());
            entries.push(entry);
        }
        Opened::Zip(spool) => collect_zip(spool.as_deref().unwrap_or(archive), &mut entries)?,
        Opened::SevenZ(spool) => {
            collect_sevenz(spool.as_deref().unwrap_or(archive), password, &mut entries)?
        }
        #[cfg(feature = "rar")]
        Opened::Rar(spool) => collect_rar(spool.as_deref().unwrap_or(archive), &mut entries)?,
    }
    Ok(entries)
}

/// The name a raw stream's single member gets: the archive's file name with
/// the codec suffix taken off, which is what `xc unpack a.txt.zst` writes.
fn raw_member_name(archive: &Path) -> PathBuf {
    let name = archive
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("data");
    for suffix in [".zst", ".gz", ".xz", ".bz2", ".lz4"] {
        if let Some(stem) = name.strip_suffix(suffix) {
            return PathBuf::from(stem);
        }
    }
    PathBuf::from(name)
}

/// tar carries no per-member compression, so `packed`, `crc32` and `method`
/// are all absent by construction; the container's checksum is over the header,
/// not the data, and is not a content CRC a UI could show beside 7z's.
fn collect_tar<R: Read>(reader: R, entries: &mut Vec<Entry>) -> Result<(), Error> {
    let reader = std::io::BufReader::with_capacity(1 << 20, reader);
    let mut archive = ::tar::Archive::new(reader);
    for item in archive
        .entries()
        .map_err(|e| Error::corrupt(e.to_string()))?
    {
        let item = item.map_err(|e| Error::corrupt(e.to_string()))?;
        let kind = item.header().entry_type();
        if crate::archive::is_tar_metadata(kind) {
            continue;
        }
        let raw = path_from_bytes(&item.path_bytes());
        let name = match sanitize::normalize_member_or_root(&raw)? {
            // U8: the archive's own root is bookkeeping, not a row.
            sanitize::RootOrMember::Root if kind.is_dir() => continue,
            sanitize::RootOrMember::Root => return Err(Error::unsafe_path(&raw, "empty path")),
            sanitize::RootOrMember::Member(name) => name,
        };
        let mut entry = Entry::new(name);
        entry.is_dir = kind.is_dir();
        entry.is_link = kind.is_symlink() || kind.is_hard_link();
        if entry.is_link {
            entry.link_target = item
                .link_name_bytes()
                .map(|bytes| path_from_bytes(&bytes).display().to_string());
        }
        if kind.is_file() || kind.is_gnu_sparse() {
            entry.size = item.size();
        }
        entry.mode = item.header().mode().ok();
        entry.mtime = item
            .header()
            .mtime()
            .ok()
            .and_then(|mtime| i64::try_from(mtime).ok());
        entries.push(entry);
    }
    Ok(())
}

/// ZIP is the richest container xc reads: every field is present.
fn collect_zip(path: &Path, entries: &mut Vec<Entry>) -> Result<(), Error> {
    let input = std::fs::File::open(path).map_err(|e| Error::io_path(path, e))?;
    let mut reader = ::zip::ZipArchive::new(input)
        .map_err(|e| Error::corrupt(format!("{}: {e}", path.display())))?;
    for index in 0..reader.len() {
        // `by_index_raw` reads the header without decrypting, which is what
        // lets an encrypted archive be *browsed* before a password is asked
        // for -- the flow the handoff's inline password prompt depends on.
        let member = reader
            .by_index_raw(index)
            .map_err(|e| Error::corrupt(format!("{}: {e}", path.display())))?;
        let stored = member.name().replace('\\', "/");
        if sanitize::is_archive_root_name(Path::new(&stored)) {
            continue;
        }
        let name = sanitize::normalize_member(Path::new(&stored))?;
        let mut entry = Entry::new(name);
        entry.is_dir = member.is_dir();
        entry.is_link = member.is_symlink();
        entry.size = member.size();
        entry.packed = Some(member.compressed_size());
        entry.mode = member.unix_mode();
        entry.crc32 = Some(member.crc32());
        entry.method = Some(member.compression().to_string());
        entry.encrypted = member.encrypted();
        entry.mtime = member
            .last_modified()
            .and_then(|time| time::OffsetDateTime::try_from(time).ok())
            .map(|time| time.unix_timestamp());
        // A ZIP symlink's target is its member *content*, so reading it means
        // decompressing (and decrypting) the member. Browsing must not pay
        // that, and must not fail on it; the target is filled in on demand by
        // whatever asks to follow the link.
        entries.push(entry);
    }
    Ok(())
}

/// 7z as xc writes it stores no POSIX mode and no links, so those stay `None`
/// and `false`. `method` is absent because the per-folder coder chain is not
/// exposed by the reader, and reporting the archive's default method as if it
/// were the member's would be a guess.
fn collect_sevenz(
    path: &Path,
    password: Option<&Secret>,
    entries: &mut Vec<Entry>,
) -> Result<(), Error> {
    use sevenz_rust2::{ArchiveReader, Password};

    // Two opens, both header-only. The first answers "is this archive's header
    // encrypted", which is the only per-member encryption fact 7z exposes to a
    // reader: xc's own writer encrypts the header whenever it encrypts content
    // (`set_encrypt_header(password.is_some())`), so a header that opens
    // without a password came from an unencrypted archive.
    let header_encrypted = ArchiveReader::open(path, Password::empty()).is_err();
    let supplied = password
        .map(|secret| Password::new(secret.as_str()))
        .unwrap_or_else(Password::empty);
    let reader =
        ArchiveReader::open(path, supplied).map_err(|e| crate::archive::sz_password(path, e))?;
    for member in &reader.archive().files {
        if member.is_anti_item {
            continue;
        }
        let stored = member.name.replace('\\', "/");
        if sanitize::is_archive_root_name(Path::new(&stored)) {
            continue;
        }
        let name = sanitize::normalize_member(Path::new(&stored))?;
        let mut entry = Entry::new(name);
        entry.is_dir = member.is_directory;
        entry.size = member.size;
        entry.packed = Some(member.compressed_size);
        entry.crc32 = member.has_crc.then_some(member.crc as u32);
        entry.encrypted = header_encrypted;
        if member.has_last_modified_date {
            let modified: std::time::SystemTime = member.last_modified_date.into();
            entry.mtime = modified
                .duration_since(std::time::SystemTime::UNIX_EPOCH)
                .ok()
                .map(|since| since.as_secs() as i64);
        }
        entries.push(entry);
    }
    Ok(())
}

/// RAR records a content CRC and a method number but no packed size per member
/// through this reader, and its timestamps are MS-DOS local time with no zone.
#[cfg(feature = "rar")]
fn collect_rar(path: &Path, entries: &mut Vec<Entry>) -> Result<(), Error> {
    let opened = unrar_ng::Archive::new(&path)
        .open_for_listing()
        .map_err(|e| Error::corrupt(format!("{}: {e}", path.display())))?;
    for member in opened {
        let member = member.map_err(|e| Error::corrupt(format!("{}: {e}", path.display())))?;
        let stored = PathBuf::from(member.filename.to_string_lossy().replace('\\', "/"));
        let is_dir = member.is_directory();
        let name = match sanitize::normalize_member_or_root(&stored)? {
            sanitize::RootOrMember::Root if is_dir => continue,
            sanitize::RootOrMember::Root => return Err(Error::unsafe_path(&stored, "empty path")),
            sanitize::RootOrMember::Member(name) => name,
        };
        let mut entry = Entry::new(name);
        entry.is_dir = is_dir;
        entry.size = member.unpacked_size;
        entry.crc32 = Some(member.file_crc);
        entry.encrypted = member.is_encrypted();
        entry.mtime = dos_time_to_unix(member.file_time);
        entries.push(entry);
    }
    Ok(())
}

/// MS-DOS packed date/time to a Unix timestamp.
///
/// DOS time has no time zone: it is whatever the clock said on the machine
/// that wrote it. Treating it as UTC is the convention every other reader uses,
/// and is what the `zip` crate already does for the ZIP rows above, so the two
/// containers at least agree with each other.
#[cfg(feature = "rar")]
fn dos_time_to_unix(packed: u32) -> Option<i64> {
    let seconds = ((packed & 0b1_1111) * 2) as i64;
    let minutes = ((packed >> 5) & 0b11_1111) as i64;
    let hours = ((packed >> 11) & 0b1_1111) as i64;
    let day = ((packed >> 16) & 0b1_1111) as i64;
    let month = ((packed >> 21) & 0b1111) as i64;
    let year = 1980 + ((packed >> 25) & 0b111_1111) as i64;
    if day == 0 || month == 0 || month > 12 || hours > 23 || minutes > 59 || seconds > 59 {
        return None;
    }
    // Days from the Unix epoch to year/month/day, by Howard Hinnant's
    // civil-from-days in reverse. Chosen over a date crate because `time` is
    // already a dependency for ZIP only and this needs no formatting.
    let year_adjusted = if month <= 2 { year - 1 } else { year };
    let era = if year_adjusted >= 0 {
        year_adjusted
    } else {
        year_adjusted - 399
    } / 400;
    let year_of_era = year_adjusted - era * 400;
    let day_of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = era * 146_097 + day_of_era - 719_468;
    Some(days * 86_400 + hours * 3_600 + minutes * 60 + seconds)
}

fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        PathBuf::from(std::ffi::OsString::from_vec(bytes.to_vec()))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
    }
}

#[cfg(all(test, feature = "rar"))]
mod tests {
    use super::dos_time_to_unix;

    #[test]
    fn dos_epoch_is_1980_01_01() {
        // year 0 (=1980), month 1, day 1, 00:00:00
        let packed = (1u32 << 21) | (1u32 << 16);
        assert_eq!(dos_time_to_unix(packed), Some(315_532_800));
    }

    #[test]
    fn a_known_moment_round_trips() {
        // 2024-05-17 13:24:30 -> seconds field stores 15 (30 / 2)
        let packed = ((2024 - 1980) << 25) | (5 << 21) | (17 << 16) | (13 << 11) | (24 << 5) | 15;
        assert_eq!(dos_time_to_unix(packed), Some(1_715_952_270));
    }

    #[test]
    fn a_zeroed_stamp_is_not_a_date() {
        assert_eq!(dos_time_to_unix(0), None);
    }
}
