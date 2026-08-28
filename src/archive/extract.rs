use super::Outcome;
use super::open::{self, Opened};
use super::sanitize;
use crate::error::Error;
use crate::format::{Codec, Format};
use crate::plan::{Job, Kind};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use std::ffi::OsStr;
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;

pub fn extract(job: &Job) -> Result<Outcome, Error> {
    let Kind::Extract { archive, dest_dir } = &job.kind else {
        return Err(Error::usage(
            "internal error: extract called without extract job",
        ));
    };
    chdir(job)?;
    let hint = Some(Format {
        container: job.container,
        codec: job.codec,
    });
    let (format, opened) = open::open(archive, hint)?;
    match opened {
        Opened::Tar(reader) => extract_tar(reader, dest_dir, job),
        Opened::Raw(reader) => extract_raw(reader, archive, dest_dir, format, job),
        Opened::SevenZ => super::sevenzip::extract(job, archive, dest_dir),
    }
}

pub fn list(job: &Job) -> Result<Outcome, Error> {
    let archive = match &job.kind {
        Kind::List { archive } | Kind::Test { archive } | Kind::Extract { archive, .. } => archive,
        Kind::Create { .. } => {
            return Err(Error::usage("internal error: list called on create job"));
        }
    };
    chdir(job)?;
    let hint = Some(Format {
        container: job.container,
        codec: job.codec,
    });
    let (format, opened) = open::open(archive, hint)?;
    match opened {
        Opened::Tar(reader) => list_tar(reader, job, /*discard*/ false),
        Opened::Raw(_) => {
            writeln!(
                io::stdout(),
                "{}",
                raw_output_name(archive, format).display()
            )?;
            Ok(Outcome::Success)
        }
        Opened::SevenZ => super::sevenzip::list(archive, job.verbosity()),
    }
}

pub fn test_archive(job: &Job) -> Result<Outcome, Error> {
    let archive = match &job.kind {
        Kind::Test { archive } | Kind::List { archive } | Kind::Extract { archive, .. } => archive,
        Kind::Create { .. } => {
            return Err(Error::usage("internal error: test called on create job"));
        }
    };
    chdir(job)?;
    let hint = Some(Format {
        container: job.container,
        codec: job.codec,
    });
    let (format, opened) = open::open(archive, hint)?;
    match opened {
        Opened::Tar(reader) => list_tar(reader, job, /*discard*/ true),
        Opened::Raw(mut reader) => {
            io::copy(&mut reader, &mut io::sink())
                .map_err(|e| Error::corrupt(format!("{}: {e}", archive.display())))?;
            let _ = format;
            Ok(Outcome::Success)
        }
        Opened::SevenZ => super::sevenzip::test_archive(archive, job.threads),
    }
}

fn chdir(job: &Job) -> Result<(), Error> {
    if let Some(dir) = &job.directory {
        std::env::set_current_dir(dir).map_err(|e| Error::io_path(dir, e))?;
    }
    Ok(())
}

fn extract_tar<R: Read>(reader: R, dest_dir: &Path, job: &Job) -> Result<Outcome, Error> {
    if dest_dir.exists() && !dest_dir.is_dir() {
        return Err(Error::usage(format!(
            "destination '{}' is not a directory",
            dest_dir.display()
        )));
    }
    fs::create_dir_all(dest_dir).map_err(|e| Error::io_path(dest_dir, e))?;
    let dest_canon = dest_dir
        .canonicalize()
        .map_err(|e| Error::io_path(dest_dir, e))?;

    let mut archive = ::tar::Archive::new(reader);
    archive.set_preserve_permissions(true);
    archive.set_preserve_mtime(true);
    archive.set_overwrite(true);

    let excludes = crate::source::exclude_set(&job.exclude, &job.exclude_from)?;
    let progress = crate::progress::Progress::spinner(job);
    let mut skipped = 0u32;
    for entry in archive
        .entries()
        .map_err(|e| Error::corrupt(e.to_string()))?
    {
        let mut entry = entry.map_err(|e| Error::corrupt(e.to_string()))?;
        let raw_path = path_from_bytes(&entry.path_bytes());
        let Some(stripped) = sanitize::strip_components(&raw_path, job.strip_components) else {
            continue;
        };
        if crate::source::path_excluded(&excludes, &stripped) {
            continue;
        }
        let rel = sanitize::sanitize_member(&stripped)?;
        check_link_target(&entry, &dest_canon, &rel)?;
        let out = prepare_output_path(&dest_canon, &rel)?;
        crate::progress::log_entry(job, rel.display(), Some(entry.size()));
        progress.set_message(rel.display().to_string());
        progress.inc(1);
        match entry.unpack(&out) {
            Ok(_) => {}
            Err(e) => {
                eprintln!("xc: {}: {e}", rel.display());
                skipped += 1;
            }
        }
    }
    if skipped > 0 {
        Ok(Outcome::Partial { skipped })
    } else {
        Ok(Outcome::Success)
    }
}

fn check_link_target<R: Read>(
    entry: &::tar::Entry<'_, R>,
    dest_canon: &Path,
    rel: &Path,
) -> Result<(), Error> {
    let ty = entry.header().entry_type();
    if !ty.is_symlink() && !ty.is_hard_link() {
        return Ok(());
    }
    let Some(bytes) = entry.link_name_bytes() else {
        return Ok(());
    };
    let target = path_from_bytes(&bytes);
    if ty.is_hard_link() {
        let sanitized = sanitize::sanitize_member(&target)?;
        sanitize::ensure_inside(dest_canon, &dest_canon.join(sanitized))?;
        return Ok(());
    }
    let parent = dest_canon.join(rel.parent().unwrap_or(Path::new("")));
    sanitize::resolve_link_inside(dest_canon, &parent, &target)?;
    Ok(())
}

pub(crate) fn prepare_output_path(dest_canon: &Path, rel: &Path) -> Result<PathBuf, Error> {
    let mut cur = dest_canon.to_path_buf();
    let comps: Vec<_> = rel.components().collect();
    for (i, comp) in comps.iter().enumerate() {
        let std::path::Component::Normal(part) = comp else {
            return Err(Error::unsafe_path(rel, "invalid path component"));
        };
        cur.push(part);
        let last = i + 1 == comps.len();
        match fs::symlink_metadata(&cur) {
            Ok(meta) if meta.is_symlink() => {
                if last {
                    // Replace the symlink (don't follow it).
                    fs::remove_file(&cur).map_err(|e| Error::io_path(&cur, e))?;
                } else {
                    let real = fs::canonicalize(&cur).map_err(|e| Error::io_path(&cur, e))?;
                    sanitize::ensure_inside(dest_canon, &real)?;
                    cur = real;
                }
            }
            Ok(meta) if !last && !meta.is_dir() => {
                return Err(Error::io_path(
                    &cur,
                    io::Error::new(io::ErrorKind::AlreadyExists, "not a directory"),
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                if !last {
                    fs::create_dir(&cur).map_err(|e| Error::io_path(&cur, e))?;
                }
            }
            Err(e) => return Err(Error::io_path(&cur, e)),
        }
    }
    if let Some(parent) = cur.parent() {
        let parent = fs::canonicalize(parent).map_err(|e| Error::io_path(parent, e))?;
        sanitize::ensure_inside(dest_canon, &parent)?;
    }
    Ok(cur)
}

fn list_tar<R: Read>(reader: R, job: &Job, discard: bool) -> Result<Outcome, Error> {
    let mut archive = ::tar::Archive::new(reader);
    for entry in archive
        .entries()
        .map_err(|e| Error::corrupt(e.to_string()))?
    {
        let mut entry = entry.map_err(|e| Error::corrupt(e.to_string()))?;
        let path = path_from_bytes(&entry.path_bytes());
        if discard {
            io::copy(&mut entry, &mut io::sink())
                .map_err(|e| Error::corrupt(format!("{}: {e}", path.display())))?;
        } else if job.verbosity() >= 2 {
            writeln!(io::stdout(), "{}\t{}", entry.size(), path.display())?;
        } else {
            writeln!(io::stdout(), "{}", path.display())?;
        }
    }
    Ok(Outcome::Success)
}

fn extract_raw<R: Read>(
    reader: R,
    archive: &Path,
    dest_dir: &Path,
    format: Format,
    job: &Job,
) -> Result<Outcome, Error> {
    if dest_dir.exists() && !dest_dir.is_dir() {
        // `xc -x file.zst outfile` — dest is a file path, not a directory.
        return extract_raw_to_file(reader, dest_dir, job);
    }
    fs::create_dir_all(dest_dir).map_err(|e| Error::io_path(dest_dir, e))?;
    let name = raw_output_name(archive, format);
    let out = dest_dir.join(name);
    extract_raw_to_file(reader, &out, job)
}

fn extract_raw_to_file<R: Read>(mut reader: R, dest: &Path, job: &Job) -> Result<Outcome, Error> {
    if dest.exists() && dest.is_dir() {
        return Err(Error::usage(format!(
            "destination '{}' is a directory",
            dest.display()
        )));
    }
    if dest.exists() && !job.force {
        return Err(Error::usage(format!(
            "destination '{}' already exists (pass --force to overwrite)",
            dest.display()
        )));
    }
    if let Some(parent) = dest.parent()
        && !parent.as_os_str().is_empty()
        && !parent.exists()
    {
        fs::create_dir_all(parent).map_err(|e| Error::io_path(parent, e))?;
    }
    let mut file = File::create(dest).map_err(|e| Error::io_path(dest, e))?;
    io::copy(&mut reader, &mut file)
        .map_err(|e| Error::corrupt(format!("{}: {e}", dest.display())))?;
    file.sync_all().map_err(|e| Error::io_path(dest, e))?;
    Ok(Outcome::Success)
}

fn raw_output_name(archive: &Path, format: Format) -> PathBuf {
    let name = archive.file_name().unwrap_or_else(|| OsStr::new("data"));
    let s = name.to_string_lossy();
    let stripped = match format.codec {
        Codec::Zstd => s.strip_suffix(".zst").unwrap_or(&s),
        Codec::Gzip => s
            .strip_suffix(".gz")
            .or_else(|| s.strip_suffix(".tgz"))
            .unwrap_or(&s),
        Codec::Xz => s.strip_suffix(".xz").unwrap_or(&s),
        Codec::None => &s,
    };
    PathBuf::from(stripped)
}

fn path_from_bytes(bytes: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        PathBuf::from(OsStr::from_bytes(bytes))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(bytes).as_ref())
    }
}
