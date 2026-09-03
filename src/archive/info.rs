use super::Outcome;
use super::open::{self, Opened};
use super::sanitize;
use crate::cli::ListOutputFormat;
use crate::error::Error;
use crate::format::Format;
use serde::Serialize;
use std::fs::File;
use std::io::{self, IsTerminal, Read, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Serialize)]
pub struct InfoReport {
    pub schema_version: &'static str,
    pub archive: String,
    pub format: String,
    pub container: String,
    pub codec: String,
    pub encrypted: bool,
    pub members: u64,
    pub regular_files: u64,
    pub directories: u64,
    pub links: u64,
    pub special_files: u64,
    pub logical_size: u64,
    pub compressed_size: Option<u64>,
    pub oldest_mtime: Option<i64>,
    pub newest_mtime: Option<i64>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Serialize)]
struct ListMember {
    name: String,
    #[serde(rename = "type")]
    member_type: String,
    logical_size: u64,
    compressed_size: Option<u64>,
    mode: Option<u32>,
    owner_uid: Option<u64>,
    owner_gid: Option<u64>,
    mtime: Option<i64>,
    link_target: Option<String>,
}

#[derive(Debug, Serialize)]
struct ListDocument {
    schema_version: &'static str,
    members: Vec<ListMember>,
}

impl InfoReport {
    fn new(path: &Path, format: Format, compressed_size: Option<u64>) -> Self {
        Self {
            schema_version: "xc.info.v1",
            archive: path.display().to_string(),
            format: format.describe().to_string(),
            container: format.container.as_str().to_string(),
            codec: format.codec.as_str().to_string(),
            encrypted: false,
            members: 0,
            regular_files: 0,
            directories: 0,
            links: 0,
            special_files: 0,
            logical_size: 0,
            compressed_size,
            oldest_mtime: None,
            newest_mtime: None,
            warnings: Vec::new(),
        }
    }

    fn add_mtime(&mut self, seconds: i64) {
        self.oldest_mtime = Some(self.oldest_mtime.map_or(seconds, |old| old.min(seconds)));
        self.newest_mtime = Some(self.newest_mtime.map_or(seconds, |new| new.max(seconds)));
    }
}

pub fn run(
    path: &Path,
    hint: Option<Format>,
    json: bool,
    progress: crate::cli::ProgressMode,
) -> Result<Outcome, Error> {
    let compressed_size = (path != Path::new("-"))
        .then(|| std::fs::metadata(path).ok().map(|meta| meta.len()))
        .flatten();
    // `info` decodes the whole archive to count members, so it is the command
    // most likely to look like a hang. The table prints after the bar.
    let bar = crate::progress::Progress::inspecting(progress);
    let (format, opened) = open::open_measured(path, hint, &bar)?;
    let mut report = InfoReport::new(path, format, compressed_size);
    match opened {
        Opened::Tar(reader, _volume) => inspect_tar(reader, &mut report)?,
        Opened::Raw(mut reader, _volume) => {
            report.members = 1;
            report.regular_files = 1;
            report.logical_size = io::copy(&mut reader, &mut io::sink())
                .map_err(|e| Error::corrupt(format!("{}: {e}", path.display())))?;
        }
        Opened::Zip(spool) => inspect_zip(spool.as_deref().unwrap_or(path), &mut report)?,
        Opened::SevenZ(spool) => inspect_sevenz(spool.as_deref().unwrap_or(path), &mut report)?,
        #[cfg(feature = "rar")]
        Opened::Rar(spool) => {
            let source = spool.as_deref().unwrap_or(path);
            let (total, files, dirs, logical) = super::rar::inspect(source)?;
            report.members = total;
            report.regular_files = files;
            report.directories = dirs;
            report.logical_size = logical;
        }
    }
    if report.compressed_size.is_none() {
        report
            .warnings
            .push("compressed size is unavailable for stdin input".to_string());
    }
    if json {
        let text = serde_json::to_string_pretty(&report)
            .map_err(|e| Error::Io(io::Error::other(e.to_string())))?;
        writeln!(io::stdout(), "{text}")?;
    } else {
        write_human(&report)?;
    }
    Ok(Outcome::Success)
}

pub fn list_format(
    path: &Path,
    hint: Option<Format>,
    output_format: ListOutputFormat,
    progress: crate::cli::ProgressMode,
) -> Result<Outcome, Error> {
    // On a terminal the member names scrolling past *are* the progress, and
    // `--format json` must never have anything on stderr competing with a
    // machine reader. Both resolve to no display at all.
    let progress = if output_format == ListOutputFormat::Json || io::stderr().is_terminal() {
        crate::cli::ProgressMode::Off
    } else {
        progress
    };
    let bar = crate::progress::Progress::inspecting(progress);
    let (format, opened) = open::open_measured(path, hint, &bar)?;
    let mut members = Vec::new();
    match opened {
        Opened::Tar(reader, _volume) => collect_tar(reader, &mut members)?,
        Opened::Raw(mut reader, _volume) => {
            let size = io::copy(&mut reader, &mut io::sink())
                .map_err(|e| Error::corrupt(format!("{}: {e}", path.display())))?;
            members.push(ListMember {
                name: "data".to_string(),
                member_type: "file".to_string(),
                logical_size: size,
                compressed_size: None,
                mode: None,
                owner_uid: None,
                owner_gid: None,
                mtime: None,
                link_target: None,
            });
        }
        Opened::Zip(spool) => collect_zip(spool.as_deref().unwrap_or(path), &mut members)?,
        Opened::SevenZ(spool) => collect_sevenz(spool.as_deref().unwrap_or(path), &mut members)?,
        #[cfg(feature = "rar")]
        Opened::Rar(spool) => {
            for (name, size, is_dir) in super::rar::members(spool.as_deref().unwrap_or(path))? {
                members.push(ListMember {
                    name: name.display().to_string(),
                    member_type: if is_dir { "directory" } else { "file" }.to_string(),
                    logical_size: size,
                    compressed_size: None,
                    mode: None,
                    owner_uid: None,
                    owner_gid: None,
                    mtime: None,
                    link_target: None,
                });
            }
        }
    }
    match output_format {
        ListOutputFormat::Names => {
            for member in &members {
                writeln!(io::stdout(), "{}", member.name)?;
            }
        }
        ListOutputFormat::Long => {
            for member in &members {
                writeln!(
                    io::stdout(),
                    "{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
                    member.member_type,
                    member.logical_size,
                    member
                        .compressed_size
                        .map_or_else(|| "-".to_string(), |n| n.to_string()),
                    member
                        .mode
                        .map_or_else(|| "-".to_string(), |n| format!("{n:o}")),
                    member
                        .owner_uid
                        .map_or_else(|| "-".to_string(), |n| n.to_string()),
                    member
                        .owner_gid
                        .map_or_else(|| "-".to_string(), |n| n.to_string()),
                    member
                        .mtime
                        .map_or_else(|| "-".to_string(), |n| n.to_string()),
                    member.link_target.as_deref().unwrap_or("-"),
                    member.name
                )?;
            }
        }
        ListOutputFormat::Json => {
            let document = ListDocument {
                schema_version: "xc.list.v1",
                members,
            };
            let text = serde_json::to_string_pretty(&document)
                .map_err(|e| Error::Io(io::Error::other(e.to_string())))?;
            writeln!(io::stdout(), "{text}")?;
        }
    }
    let _ = format;
    Ok(Outcome::Success)
}

/// Collect archive member names for higher-level catalog operations without
/// coupling those operations to the human/JSON list renderer.
pub fn member_names(path: &Path) -> Result<Vec<String>, Error> {
    let (_, opened) = open::open(path, None)?;
    let mut members = Vec::new();
    match opened {
        Opened::Tar(reader, _volume) => collect_tar(reader, &mut members)?,
        Opened::Raw(mut reader, _volume) => {
            let _ = io::copy(&mut reader, &mut io::sink())
                .map_err(|e| Error::corrupt(format!("{}: {e}", path.display())))?;
            members.push(ListMember {
                name: "data".to_string(),
                member_type: "file".to_string(),
                logical_size: 0,
                compressed_size: None,
                mode: None,
                owner_uid: None,
                owner_gid: None,
                mtime: None,
                link_target: None,
            });
        }
        Opened::Zip(spool) => collect_zip(spool.as_deref().unwrap_or(path), &mut members)?,
        Opened::SevenZ(spool) => collect_sevenz(spool.as_deref().unwrap_or(path), &mut members)?,
        #[cfg(feature = "rar")]
        Opened::Rar(spool) => {
            for (name, size, is_dir) in super::rar::members(spool.as_deref().unwrap_or(path))? {
                members.push(ListMember {
                    name: name.display().to_string(),
                    member_type: if is_dir { "directory" } else { "file" }.to_string(),
                    logical_size: size,
                    compressed_size: None,
                    mode: None,
                    owner_uid: None,
                    owner_gid: None,
                    mtime: None,
                    link_target: None,
                });
            }
        }
    }
    Ok(members.into_iter().map(|member| member.name).collect())
}

/// Column the values start in. One constant rather than a padded literal per
/// line, which is how six of the twelve rows had drifted a column right of the
/// others. Sized to the longest label, `compressed size:`, plus a space.
const INFO_LABEL_WIDTH: usize = 17;

/// A size a person can read, with the exact count kept alongside it.
///
/// `info` is an inspection command, so the byte count is often the point;
/// dropping it in favour of "1.00 GiB" would lose information the caller came
/// for. Below a kibibyte `fmt_bytes` already prints exact bytes, so the
/// parenthetical would just repeat itself.
fn human_size(bytes: u64) -> String {
    let human = crate::stats::fmt_bytes(bytes);
    if bytes < 1024 {
        human
    } else {
        format!("{human} ({bytes} bytes)")
    }
}

/// A member timestamp as an ISO 8601 instant in UTC.
///
/// Fixed offset and fixed width, so output stays stable across machines and
/// stays sortable as text. Archives can carry timestamps outside the range
/// `time` can represent; those print as the raw epoch value rather than
/// failing the whole command.
fn timestamp(seconds: i64) -> String {
    match time::OffsetDateTime::from_unix_timestamp(seconds) {
        Ok(at) => format!(
            "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z",
            at.year(),
            at.month() as u8,
            at.day(),
            at.hour(),
            at.minute(),
            at.second()
        ),
        Err(_) => format!("{seconds} (out of range)"),
    }
}

fn write_human(report: &InfoReport) -> Result<(), Error> {
    let mut out = io::stdout().lock();
    let mut row = |label: &str, value: &str| -> Result<(), Error> {
        writeln!(out, "{:<INFO_LABEL_WIDTH$}{value}", format!("{label}:"))?;
        Ok(())
    };

    row("archive", &report.archive)?;
    row("format", &report.format)?;
    row("members", &report.members.to_string())?;
    row("regular files", &report.regular_files.to_string())?;
    row("directories", &report.directories.to_string())?;
    row("links", &report.links.to_string())?;
    row("special files", &report.special_files.to_string())?;
    row("logical size", &human_size(report.logical_size))?;
    row(
        "compressed size",
        &report
            .compressed_size
            .map_or_else(|| "unknown".to_string(), human_size),
    )?;
    row("encrypted", &report.encrypted.to_string())?;
    if let Some(oldest) = report.oldest_mtime {
        let newest = report.newest_mtime.unwrap_or(oldest);
        // A single-member archive, or one written in a single second, has no
        // range to show.
        let value = if oldest == newest {
            timestamp(oldest)
        } else {
            format!("{}..{}", timestamp(oldest), timestamp(newest))
        };
        row("mtime range", &value)?;
    }
    for warning in &report.warnings {
        row("warning", warning)?;
    }
    Ok(())
}

/// Summarize a tar archive in one streaming pass.
///
/// Inspection materializes nothing, so members are validated as they are read
/// rather than from a spooled copy of the decoded tar. Temporary-space use is
/// O(1) in archive size.
fn inspect_tar<R: Read>(reader: R, report: &mut InfoReport) -> Result<(), Error> {
    // See `extract_tar`: unbuffered, each member costs three tiny reads.
    let reader = std::io::BufReader::with_capacity(1 << 20, reader);
    let root = std::env::current_dir().map_err(Error::Io)?;
    let mut validator = super::extract::MemberValidator::new();
    let mut archive = ::tar::Archive::new(reader);
    for item in archive
        .entries()
        .map_err(|e| Error::corrupt(e.to_string()))?
    {
        let entry = item.map_err(|e| Error::corrupt(e.to_string()))?;
        let name = normalize_tar_name(&entry)?;
        validator.accept(&entry, &root, Path::new(&name))?;
        report.members += 1;
        let ty = entry.header().entry_type();
        if ty.is_dir() {
            report.directories += 1;
        } else if ty.is_symlink() || ty.is_hard_link() {
            report.links += 1;
        } else if ty.is_file() || ty.is_gnu_sparse() {
            report.regular_files += 1;
            report.logical_size = report.logical_size.saturating_add(entry.size());
        } else {
            report.special_files += 1;
        }
        if let Ok(mtime) = entry.header().mtime()
            && let Ok(mtime) = i64::try_from(mtime)
        {
            report.add_mtime(mtime);
        }
    }
    Ok(())
}

/// Collect tar members in one streaming pass, validated as they are read.
fn collect_tar<R: Read>(reader: R, members: &mut Vec<ListMember>) -> Result<(), Error> {
    let reader = std::io::BufReader::with_capacity(1 << 20, reader);
    let root = std::env::current_dir().map_err(Error::Io)?;
    let mut validator = super::extract::MemberValidator::new();
    let mut archive = ::tar::Archive::new(reader);
    for item in archive
        .entries()
        .map_err(|e| Error::corrupt(e.to_string()))?
    {
        let entry = item.map_err(|e| Error::corrupt(e.to_string()))?;
        let ty = entry.header().entry_type();
        let (member_type, link_target) = if ty.is_dir() {
            ("directory", None)
        } else if ty.is_symlink() {
            ("symlink", Some(entry_link_target(&entry)?))
        } else if ty.is_hard_link() {
            ("hardlink", Some(entry_link_target(&entry)?))
        } else if ty.is_file() || ty.is_gnu_sparse() {
            ("file", None)
        } else {
            ("special", None)
        };
        let name = normalize_tar_name(&entry)?;
        validator.accept(&entry, &root, Path::new(&name))?;
        members.push(ListMember {
            name,
            member_type: member_type.to_string(),
            logical_size: entry.size(),
            compressed_size: None,
            mode: entry.header().mode().ok(),
            owner_uid: entry.header().uid().ok(),
            owner_gid: entry.header().gid().ok(),
            mtime: entry
                .header()
                .mtime()
                .ok()
                .and_then(|mtime| i64::try_from(mtime).ok()),
            link_target,
        });
    }
    Ok(())
}

fn inspect_zip(path: &Path, report: &mut InfoReport) -> Result<(), Error> {
    let input = File::open(path).map_err(|e| Error::io_path(path, e))?;
    let mut reader = ::zip::ZipArchive::new(input)
        .map_err(|e| Error::corrupt(format!("{}: {e}", path.display())))?;
    super::zip::validate_archive(path, Path::new("xc-validation-root"), None)?;
    for index in 0..reader.len() {
        let entry = reader
            .by_index(index)
            .map_err(|e| Error::corrupt(format!("{}: {e}", path.display())))?;
        report.members += 1;
        report.encrypted |= entry.encrypted();
        if entry.is_dir() {
            report.directories += 1;
        } else if entry.is_symlink() {
            report.links += 1;
        } else {
            report.regular_files += 1;
            report.logical_size = report.logical_size.saturating_add(entry.size());
        }
        if let Some(time) = entry.last_modified()
            && let Ok(system_time) =
                time::OffsetDateTime::try_from(time).map(std::time::SystemTime::from)
            && let Ok(duration) = system_time.duration_since(std::time::SystemTime::UNIX_EPOCH)
        {
            report.add_mtime(duration.as_secs() as i64);
        }
    }
    if report.encrypted {
        report.warnings.push(
            "one or more ZIP members are encrypted; decryption is not attempted by info"
                .to_string(),
        );
    }
    Ok(())
}

fn collect_zip(path: &Path, members: &mut Vec<ListMember>) -> Result<(), Error> {
    let input = File::open(path).map_err(|e| Error::io_path(path, e))?;
    let mut reader = ::zip::ZipArchive::new(input)
        .map_err(|e| Error::corrupt(format!("{}: {e}", path.display())))?;
    super::zip::validate_archive(path, Path::new("xc-validation-root"), None)?;
    for index in 0..reader.len() {
        let mut entry = reader
            .by_index(index)
            .map_err(|e| Error::corrupt(format!("{}: {e}", path.display())))?;
        let path = sanitize::normalize_member(Path::new(&entry.name().replace('\\', "/")))?;
        let is_dir = entry.is_dir();
        let is_link = entry.is_symlink();
        let link_target = if is_link {
            let mut target = String::new();
            entry
                .read_to_string(&mut target)
                .map_err(|e| Error::corrupt(format!("{}: {e}", path.display())))?;
            Some(target)
        } else {
            None
        };
        let mtime = entry
            .last_modified()
            .and_then(|time| time::OffsetDateTime::try_from(time).ok())
            .map(|time| time.unix_timestamp());
        members.push(ListMember {
            name: path.display().to_string(),
            member_type: if is_dir {
                "directory"
            } else if is_link {
                "symlink"
            } else {
                "file"
            }
            .to_string(),
            logical_size: entry.size(),
            compressed_size: Some(entry.compressed_size()),
            mode: entry.unix_mode(),
            owner_uid: None,
            owner_gid: None,
            mtime,
            link_target,
        });
    }
    Ok(())
}

fn inspect_sevenz(path: &Path, report: &mut InfoReport) -> Result<(), Error> {
    let reader = sevenz_rust2::ArchiveReader::open(path, sevenz_rust2::Password::empty())
        .map_err(|e| Error::corrupt(format!("{}: {e}", path.display())))?;
    super::sevenzip::validate_archive(&reader)?;
    for entry in &reader.archive().files {
        if entry.is_anti_item {
            report
                .warnings
                .push("7z anti-item omitted from totals".to_string());
            continue;
        }
        report.members += 1;
        if entry.is_directory {
            report.directories += 1;
        } else {
            report.regular_files += 1;
            report.logical_size = report.logical_size.saturating_add(entry.size);
        }
        if entry.has_last_modified_date {
            let modified: std::time::SystemTime = entry.last_modified_date.into();
            if let Ok(seconds) = modified.duration_since(std::time::SystemTime::UNIX_EPOCH) {
                report.add_mtime(seconds.as_secs() as i64);
            }
        }
    }
    report.warnings.push(
        "7z owner IDs, special files, and native links are not portable metadata in this report"
            .to_string(),
    );
    Ok(())
}

fn collect_sevenz(path: &Path, members: &mut Vec<ListMember>) -> Result<(), Error> {
    let reader = sevenz_rust2::ArchiveReader::open(path, sevenz_rust2::Password::empty())
        .map_err(|e| Error::corrupt(format!("{}: {e}", path.display())))?;
    super::sevenzip::validate_archive(&reader)?;
    for entry in &reader.archive().files {
        if entry.is_anti_item {
            continue;
        }
        members.push(ListMember {
            name: entry.name.replace('\\', "/"),
            member_type: if entry.is_directory {
                "directory"
            } else {
                "file"
            }
            .to_string(),
            logical_size: entry.size,
            compressed_size: Some(entry.compressed_size),
            mode: None,
            owner_uid: None,
            owner_gid: None,
            mtime: if entry.has_last_modified_date {
                let modified: std::time::SystemTime = entry.last_modified_date.into();
                modified
                    .duration_since(std::time::SystemTime::UNIX_EPOCH)
                    .ok()
                    .map(|duration| duration.as_secs() as i64)
            } else {
                None
            },
            link_target: None,
        });
    }
    Ok(())
}

fn normalize_tar_name<R: Read>(entry: &::tar::Entry<'_, R>) -> Result<String, Error> {
    let raw = path_from_bytes(&entry.path_bytes());
    Ok(sanitize::normalize_member(&raw)?.display().to_string())
}

fn entry_link_target<R: Read>(entry: &::tar::Entry<'_, R>) -> Result<String, Error> {
    Ok(entry
        .link_name_bytes()
        .map(|bytes| path_from_bytes(&bytes).display().to_string())
        .unwrap_or_default())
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
