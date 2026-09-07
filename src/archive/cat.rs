//! Print one archive member to stdout (`xc cat`, U11).
//!
//! The A18 stream contract: stdout carries only the member's bytes,
//! everything else goes to stderr. Each format decodes until it finds the
//! requested normalized name; unsafe members fail closed on the way past,
//! exactly as listing does. Directories, links, and other non-file members
//! are usage errors that name `--only`, as are raw streams, which have no
//! member names at all.

use super::extract::ReadOp;
use super::open::{self, Opened};
use super::sanitize;
use crate::error::Error;
use std::cell::RefCell;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

/// Print the requested member's bytes to stdout.
pub fn cat(archive: &Path, member: &Path) -> Result<(), Error> {
    let wanted = sanitize::normalize_member(member).map_err(|error| {
        Error::usage(format!(
            "invalid member '{member}': {error}",
            member = member.display()
        ))
    })?;
    // A progress display without flags to tune it: a bar on a terminal
    // (a late member in a big archive is a wait worth narrating),
    // withheld sentences otherwise.
    let progress = crate::progress::Progress::inspecting(crate::cli::ProgressMode::Auto);
    let (_, opened) = open::open_measured(archive, None, &progress)
        .map_err(|e| super::extract::describe_read_failure(archive, ReadOp::List, e))?;
    match opened {
        Opened::Tar(reader, _volume) => cat_tar(reader, archive, &wanted),
        Opened::Raw(..) => Err(Error::usage(format!(
            "xc cat reads a named member, but {} is a raw compressed stream with no member names",
            archive.display(),
        ))),
        Opened::Zip(spool) => cat_zip(spool.as_deref().unwrap_or(archive), archive, &wanted),
        Opened::SevenZ(spool) => cat_sevenz(spool.as_deref().unwrap_or(archive), archive, &wanted),
        #[cfg(feature = "rar")]
        Opened::Rar(spool) => cat_rar(spool.as_deref().unwrap_or(archive), archive, &wanted),
    }
    .map_err(|e| super::extract::describe_read_failure(archive, ReadOp::List, e))
}

/// The `--only` pointer every non-file refusal carries.
fn restore_instead(archive: &Path, member: &Path, what: &str) -> Error {
    Error::usage(format!(
        "{} is {what}; xc cat reads one file member — restore it with `xc unpack {} --only {}`",
        crate::shell::quote(member),
        crate::shell::quote(archive),
        crate::shell::quote(member),
    ))
}

fn missing(archive: &Path, member: &Path) -> Error {
    Error::usage(format!(
        "requested member {} was not found in {}",
        crate::shell::quote(member),
        crate::shell::quote(archive),
    ))
}

/// Which side of a copy gave way. `io::copy` collapses both into one
/// `io::Error`, which is how a decode failure used to be reported as a stdout
/// write failure; keeping them apart lets the diagnostic name the real cause.
enum CopyFailure {
    /// The archive would not decode.
    Read(io::Error),
    /// The destination would not take the bytes.
    Write(io::Error),
}

/// `io::copy`, but saying which end failed.
fn copy_split<R: Read + ?Sized, W: Write + ?Sized>(
    reader: &mut R,
    writer: &mut W,
) -> Result<(), CopyFailure> {
    let mut buf = vec![0u8; 128 * 1024];
    loop {
        let read = match reader.read(&mut buf) {
            Ok(0) => return Ok(()),
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(CopyFailure::Read(error)),
        };
        writer.write_all(&buf[..read]).map_err(CopyFailure::Write)?;
    }
}

/// Copy the held member out to stdout, once the archive has been vouched for.
fn emit(mut spool: std::fs::File) -> Result<(), Error> {
    spool.seek(SeekFrom::Start(0)).map_err(Error::Io)?;
    let stdout = io::stdout();
    let mut out = stdout.lock();
    copy_split(&mut spool, &mut out).map_err(|failure| match failure {
        CopyFailure::Read(error) => Error::Io(error),
        CopyFailure::Write(error) => Error::io_path("-", error),
    })?;
    out.flush().map_err(|e| Error::io_path("-", e))?;
    Ok(())
}

fn cat_tar<R: Read>(reader: R, archive: &Path, wanted: &Path) -> Result<(), Error> {
    let reader = io::BufReader::with_capacity(1 << 20, reader);
    let root = std::env::current_dir().map_err(Error::Io)?;
    let mut validator = super::extract::MemberValidator::new();
    let mut archive_reader = ::tar::Archive::new(reader);
    // A3, fail closed: the zip, 7z and rar paths validate the whole container
    // before they decode anything, and tar has to reach the same verdict.
    // A tar arrives as a one-shot stream — it may be stdin, and a compressed
    // one cannot be rewound — so there is no second pass to take: the run
    // decodes to the end of the archive, refusing an unsafe or duplicate
    // member wherever it sits, and the wanted member waits in an unlinked
    // temporary file until the whole listing has been vouched for. Nothing
    // reaches stdout before that, which is the point.
    let mut held: Option<std::fs::File> = None;
    for entry in archive_reader
        .entries()
        .map_err(|e| Error::corrupt(e.to_string()))?
    {
        let mut entry = entry.map_err(|e| Error::corrupt(e.to_string()))?;
        let raw = path_from_bytes(&entry.path_bytes());
        let name = match sanitize::normalize_member_or_root(&raw)? {
            sanitize::RootOrMember::Root if entry.header().entry_type().is_dir() => continue,
            sanitize::RootOrMember::Root => {
                return Err(Error::unsafe_path(&raw, "empty path"));
            }
            sanitize::RootOrMember::Member(name) => name,
        };
        // Duplicate normalized names are refused here, so the wanted member is
        // matched at most once and tar's last-wins rule never comes up.
        validator.accept(&entry, &root, &name)?;
        if name != wanted {
            io::copy(&mut entry, &mut io::sink()).map_err(|e| Error::corrupt(e.to_string()))?;
            continue;
        }
        let ty = entry.header().entry_type();
        if ty.is_dir() {
            return Err(restore_instead(archive, wanted, "a directory"));
        }
        if ty.is_symlink() || ty.is_hard_link() {
            return Err(restore_instead(archive, wanted, "a link"));
        }
        if !ty.is_file() && !ty.is_gnu_sparse() {
            return Err(restore_instead(archive, wanted, "not a regular file"));
        }
        let mut spool = tempfile::tempfile().map_err(Error::Io)?;
        copy_split(&mut entry, &mut spool).map_err(|failure| match failure {
            CopyFailure::Read(error) => Error::corrupt(error.to_string()),
            CopyFailure::Write(error) => Error::Io(error),
        })?;
        held = Some(spool);
    }
    match held {
        Some(spool) => emit(spool),
        None => Err(missing(archive, wanted)),
    }
}

fn cat_zip(path: &Path, archive: &Path, wanted: &Path) -> Result<(), Error> {
    let input = std::fs::File::open(path).map_err(|e| Error::io_path(path, e))?;
    let mut reader = ::zip::ZipArchive::new(input)
        .map_err(|e| Error::corrupt(format!("{}: {e}", archive.display())))?;
    super::zip::validate_archive(path, Path::new("xc-validation-root"), None)
        .map_err(|e| Error::corrupt(format!("{}: {e}", archive.display())))?;
    for index in 0..reader.len() {
        let mut entry = reader
            .by_index(index)
            .map_err(|e| Error::corrupt(format!("{}: {e}", archive.display())))?;
        let stored = PathBuf::from(entry.name().replace('\\', "/"));
        let name = match sanitize::normalize_member_or_root(&stored)? {
            sanitize::RootOrMember::Root if entry.is_dir() => continue,
            sanitize::RootOrMember::Root => {
                return Err(Error::unsafe_path(&stored, "empty path"));
            }
            sanitize::RootOrMember::Member(name) => name,
        };
        if name != wanted {
            continue;
        }
        if entry.is_dir() {
            return Err(restore_instead(archive, wanted, "a directory"));
        }
        if entry.is_symlink() {
            return Err(restore_instead(archive, wanted, "a link"));
        }
        let stdout = io::stdout();
        let mut out = stdout.lock();
        io::copy(&mut entry, &mut out)
            .map_err(|e| Error::corrupt(format!("{}: {e}", path.display())))?;
        out.flush().map_err(|e| Error::io_path("-", e))?;
        return Ok(());
    }
    Err(missing(archive, wanted))
}

fn cat_sevenz(path: &Path, archive: &Path, wanted: &Path) -> Result<(), Error> {
    let mut reader = sevenz_rust2::ArchiveReader::open(path, sevenz_rust2::Password::empty())
        .map_err(|e| Error::corrupt(format!("{}: {e}", archive.display())))?;
    super::sevenzip::validate_archive(&reader)
        .map_err(|e| Error::corrupt(format!("{}: {e}", archive.display())))?;
    let failure = RefCell::new(None::<Error>);
    let found = RefCell::new(false);
    // A solid 7z decodes every member of a block through one shared stream, so
    // an entry that is stepped over still has to be read to its end: leaving
    // its bytes in the block desynchronises the next member, which then fails
    // its CRC. `skip` is what makes `xc cat` work on any member but the first.
    let skip = |data: &mut dyn Read| -> Result<bool, sevenz_rust2::Error> {
        io::copy(data, &mut io::sink())
            .map_err(|error| sevenz_rust2::Error::Other(error.to_string().into()))?;
        Ok(true)
    };
    let result = reader.for_each_entries(|entry, data| {
        if entry.is_anti_item {
            return skip(data);
        }
        let stored = PathBuf::from(entry.name.replace('\\', "/"));
        let name = match sanitize::normalize_member_or_root(&stored) {
            Ok(sanitize::RootOrMember::Root) if entry.is_directory => return skip(data),
            Ok(sanitize::RootOrMember::Root) => {
                *failure.borrow_mut() = Some(Error::unsafe_path(&stored, "empty path"));
                return Err(sevenz_rust2::Error::Other(
                    "member validation failed".into(),
                ));
            }
            Ok(sanitize::RootOrMember::Member(name)) => name,
            Err(error) => {
                *failure.borrow_mut() = Some(error);
                return Err(sevenz_rust2::Error::Other(
                    "member validation failed".into(),
                ));
            }
        };
        if name.as_path() != wanted {
            return skip(data);
        }
        if entry.is_directory {
            *failure.borrow_mut() = Some(restore_instead(archive, wanted, "a directory"));
            return Err(sevenz_rust2::Error::Other("not a file member".into()));
        }
        let stdout = io::stdout();
        let mut out = stdout.lock();
        // A decode failure and a stdout failure used to arrive as the same
        // "stdout write failed"; each now says what actually gave way.
        if let Err(what) = copy_split(data, &mut out) {
            let (error, why) = match what {
                CopyFailure::Read(error) => (
                    Error::corrupt(format!("{}: {error}", archive.display())),
                    "member decode failed",
                ),
                CopyFailure::Write(error) => (Error::io_path("-", error), "stdout write failed"),
            };
            *failure.borrow_mut() = Some(error);
            return Err(sevenz_rust2::Error::Other(why.into()));
        }
        if let Err(error) = out.flush() {
            *failure.borrow_mut() = Some(Error::io_path("-", error));
            return Err(sevenz_rust2::Error::Other("stdout write failed".into()));
        }
        *found.borrow_mut() = true;
        Ok(false)
    });
    if let Some(error) = failure.into_inner() {
        return Err(error);
    }
    result.map_err(|e| Error::corrupt(format!("{}: {e}", archive.display())))?;
    if *found.borrow() {
        Ok(())
    } else {
        Err(missing(archive, wanted))
    }
}

#[cfg(feature = "rar")]
fn cat_rar(path: &Path, archive: &Path, wanted: &Path) -> Result<(), Error> {
    use unrar_ng::Archive;
    let rar_error = |e: &dyn std::fmt::Display| {
        Error::corrupt(format!("{archive}: {e}", archive = archive.display()))
    };
    let mut opened = Archive::new(&path)
        .open_for_processing()
        .map_err(|e| rar_error(&e))?;
    while let Some(header) = opened.read_header().map_err(|e| rar_error(&e))? {
        let entry = header.entry();
        let stored = PathBuf::from(entry.filename.to_string_lossy().replace('\\', "/"));
        let name = match sanitize::normalize_member_or_root(&stored)? {
            sanitize::RootOrMember::Root if entry.is_directory() => {
                opened = header.skip().map_err(|e| rar_error(&e))?;
                continue;
            }
            sanitize::RootOrMember::Root => {
                return Err(Error::unsafe_path(&stored, "empty path"));
            }
            sanitize::RootOrMember::Member(name) => name,
        };
        if name.as_path() != wanted {
            opened = header.skip().map_err(|e| rar_error(&e))?;
            continue;
        }
        if entry.is_directory() {
            return Err(restore_instead(archive, wanted, "a directory"));
        }
        let (bytes, _) = header.read().map_err(|e| rar_error(&e))?;
        let stdout = io::stdout();
        let mut out = stdout.lock();
        out.write_all(&bytes).map_err(|e| Error::io_path("-", e))?;
        out.flush().map_err(|e| Error::io_path("-", e))?;
        return Ok(());
    }
    Err(missing(archive, wanted))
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
