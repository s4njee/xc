use crate::error::Error;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use tempfile::{NamedTempFile, TempPath};

/// Split a completed archive into numbered parts. The base archive remains in
/// place until every part has been written and synced, then is removed.
pub fn split(path: &Path, size: u64) -> Result<(), Error> {
    if size == 0 {
        return Err(Error::usage("--volume-size must be greater than zero"));
    }
    let input = File::open(path).map_err(|e| Error::io_path(path, e))?;
    let length = input.metadata().map_err(|e| Error::io_path(path, e))?.len();
    let count = length.max(1).div_ceil(size);
    let width = count.to_string().len().max(3);
    let mut input = io::BufReader::new(input);
    let mut created = Vec::new();
    let mut temps = Vec::new();
    let result = (|| -> Result<(), Error> {
        for index in 1..=count {
            let final_path = part_path(path, index, width);
            let temp_name = format!(
                "{}.xc-tmp-volume-{}-{}",
                path.display(),
                std::process::id(),
                index
            );
            let temp_path = PathBuf::from(temp_name);
            temps.push(temp_path.clone());
            let mut temp = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&temp_path)
                .map_err(|e| Error::io_path(&temp_path, e))?;
            let mut remaining = size;
            let mut buffer = [0u8; 1024 * 1024];
            while remaining > 0 {
                let take = remaining.min(buffer.len() as u64) as usize;
                let read = input
                    .read(&mut buffer[..take])
                    .map_err(|e| Error::io_path(path, e))?;
                if read == 0 {
                    break;
                }
                temp.write_all(&buffer[..read])
                    .map_err(|e| Error::io_path(&temp_path, e))?;
                remaining -= read as u64;
            }
            temp.sync_all().map_err(|e| Error::io_path(&temp_path, e))?;
            drop(temp);
            fs::rename(&temp_path, &final_path).map_err(|e| Error::io_path(&final_path, e))?;
            created.push(final_path);
        }
        fs::remove_file(path).map_err(|e| Error::io_path(path, e))?;
        Ok(())
    })();
    if result.is_err() {
        for part in created {
            let _ = fs::remove_file(part);
        }
        for temp in temps {
            let _ = fs::remove_file(temp);
        }
    }
    result
}

/// Reject existing numbered parts before a create starts. Parts are never
/// silently replaced, including when the base archive uses --force.
pub fn preflight(path: &Path) -> Result<(), Error> {
    if let Some((base, _)) = numbered_base(path)
        && base != path
        && path.exists()
    {
        return Err(Error::usage(format!(
            "volume part '{}' already exists",
            path.display()
        )));
    }
    if let Some(part) = discover_part_paths(path)?.into_iter().next() {
        return Err(Error::usage(format!(
            "volume part '{}' already exists",
            part.display()
        )));
    }
    Ok(())
}

/// Assemble a complete numbered set into a bounded-on-disk temporary file.
/// Missing or non-contiguous parts fail before any archive parser runs.
pub fn spool(path: &Path) -> Result<Option<TempPath>, Error> {
    let parts = discover_part_paths(path)?;
    if parts.is_empty() {
        if numbered_base(path).is_some() {
            return Err(Error::corrupt(format!(
                "missing volume parts for {}",
                path.display()
            )));
        }
        return Ok(None);
    }
    let mut temp = NamedTempFile::new().map_err(Error::Io)?;
    for part in parts {
        let mut input = File::open(&part).map_err(|e| Error::io_path(&part, e))?;
        io::copy(&mut input, temp.as_file_mut()).map_err(|e| Error::io_path(&part, e))?;
    }
    temp.as_file_mut().sync_all().map_err(Error::Io)?;
    Ok(Some(temp.into_temp_path()))
}

fn discover_part_paths(path: &Path) -> Result<Vec<PathBuf>, Error> {
    let (base, selected) = numbered_base(path).unwrap_or_else(|| (path.to_path_buf(), None));
    let parent = base
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = base.file_name().and_then(|n| n.to_str()).ok_or_else(|| {
        Error::usage(format!(
            "volume destination '{}' is not valid UTF-8",
            base.display()
        ))
    })?;
    let prefix = format!("{name}.");
    let mut found = Vec::new();
    // A directory that does not exist holds no volume parts. Reporting the
    // failure here named the *parent* -- `xc unpack /nope/missing.tar.zst`
    // answered "/nope: No such file or directory" -- because part discovery
    // runs before the archive is ever opened. Returning empty lets the open
    // fail on the path the user actually typed. Any other error still
    // propagates: an unreadable directory is a real problem, not an absent one.
    let listing = match fs::read_dir(parent) {
        Ok(listing) => listing,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(Error::io_path(parent, e)),
    };
    for entry in listing {
        let entry = entry.map_err(|e| Error::io_path(parent, e))?;
        let candidate = entry.path();
        let Some(candidate_name) = candidate.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let Some(number) = candidate_name
            .strip_prefix(&prefix)
            .filter(|s| s.len() >= 3 && s.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|s| s.parse::<u64>().ok())
        else {
            continue;
        };
        if number > 0 {
            found.push((number, candidate));
        }
    }
    found.sort_by_key(|(number, _)| *number);
    if let Some((first, _)) = found.first()
        && *first != 1
    {
        return Err(Error::corrupt(format!(
            "missing volume part {}.001 for {}",
            base.display(),
            path.display()
        )));
    }
    for (expected, (number, _)) in (1..=found.len() as u64).zip(&found) {
        if *number != expected {
            return Err(Error::corrupt(format!(
                "missing volume part {}.{expected:03} for {}",
                base.display(),
                path.display()
            )));
        }
    }
    if let Some(selected) = selected
        && !found.iter().any(|(number, _)| *number == selected)
    {
        return Err(Error::corrupt(format!(
            "missing selected volume part {}",
            path.display()
        )));
    }
    Ok(found.into_iter().map(|(_, path)| path).collect())
}

fn numbered_base(path: &Path) -> Option<(PathBuf, Option<u64>)> {
    let name = path.file_name()?.to_str()?;
    let (base, suffix) = name.rsplit_once('.')?;
    if suffix.len() < 3 || !suffix.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let number = suffix.parse().ok()?;
    Some((path.with_file_name(base), Some(number)))
}

/// `NAME.001`, with `width` digits.
///
/// `pub(crate)` for `engine::volume_plan`, which has to name the same parts
/// this writes without writing any of them.
pub(crate) fn part_path(path: &Path, index: u64, width: usize) -> PathBuf {
    path.with_file_name(format!(
        "{}.{}",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("archive"),
        format_args!("{index:0width$}")
    ))
}
