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
    let report = self::report(path, hint, None, progress)?;
    if json {
        let text = serde_json::to_string_pretty(&report)
            .map_err(|e| Error::Io(io::Error::other(e.to_string())))?;
        writeln!(io::stdout(), "{text}")?;
    } else {
        write_human(&report)?;
    }
    Ok(Outcome::Success)
}

/// The report `run` renders, without rendering it.
///
/// Split out for `engine::info`, which needs the numbers rather than a table.
/// `run` is now this plus one `match` on the output format, so the command line
/// and an embedder cannot end up counting members differently.
///
/// `password` is used only by 7z, the one container whose *header* can be
/// encrypted; every other format's directory reads without one.
pub fn report(
    path: &Path,
    hint: Option<Format>,
    password: Option<&crate::password::Secret>,
    progress: crate::cli::ProgressMode,
) -> Result<InfoReport, Error> {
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
        Opened::SevenZ(spool) => {
            inspect_sevenz(spool.as_deref().unwrap_or(path), password, &mut report)?
        }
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
    Ok(report)
}

pub fn list_format(
    path: &Path,
    hint: Option<Format>,
    format: Option<ListOutputFormat>,
    long: bool,
    tree: bool,
    depth: Option<usize>,
    progress: crate::cli::ProgressMode,
) -> Result<Outcome, Error> {
    // U13: display selectors. `--long`/`--tree` choose the human renderers;
    // `--format` keeps the machine ones. Mixing a human renderer with an
    // explicit `--format` is a usage error rather than a precedence rule.
    if long && tree {
        return Err(Error::usage(
            "--long and --tree both select the display; pass one",
        ));
    }
    if (long || tree) && format.is_some() {
        return Err(Error::usage(
            "--long and --tree select the display format; drop --format",
        ));
    }
    // `--format long` is the old TSV under its old name: warn once, then
    // behave byte-identically until the alias is removed.
    if format == Some(ListOutputFormat::Long) {
        eprintln!(
            "xc: warning: --format long is deprecated and means tab-separated values; use --format tsv"
        );
    }
    let output_format = match (long, tree, format) {
        (true, false, _) => Display::Human,
        (false, true, _) => Display::Tree,
        (false, false, None) | (false, false, Some(ListOutputFormat::Names)) => Display::Names,
        (false, false, Some(ListOutputFormat::Tsv))
        | (false, false, Some(ListOutputFormat::Long)) => Display::Tsv,
        (false, false, Some(ListOutputFormat::Json)) => Display::Json,
        // Unreachable: long && tree and format-with-renderer error above.
        _ => Display::Names,
    };
    // On a terminal the member names scrolling past *are* the progress, and
    // `--format json` must never have anything on stderr competing with a
    // machine reader. Both resolve to no display at all.
    let progress = if output_format == Display::Json || io::stderr().is_terminal() {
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
    // U13: on a terminal the listing ends with what it walked — counts and
    // both sizes. Computed here because the JSON arm below moves `members`;
    // printed after the listing, never on a pipe, so `xc list | wc -l` is
    // unchanged.
    let summary = if io::stderr().is_terminal() {
        let logical: u64 = members.iter().map(|m| m.logical_size).sum();
        let mut summary = format!(
            "{} members, {} logical",
            crate::stats::fmt_count(members.len() as u64),
            crate::stats::fmt_bytes(logical),
        );
        if path != Path::new("-")
            && let Ok(meta) = std::fs::metadata(path)
        {
            summary.push_str(&format!(
                ", {} in the archive",
                crate::stats::fmt_bytes(meta.len())
            ));
        }
        Some(summary)
    } else {
        None
    };
    match output_format {
        Display::Names => {
            for member in &members {
                writeln!(io::stdout(), "{}", member.name)?;
            }
        }
        Display::Tsv => {
            for member in &members {
                // U12: junk members are marked with a trailing `(junk)` on
                // the name itself, so the column count the TSV readers
                // (and U13's future `--format tsv`) rely on is unchanged.
                let name = Path::new(&member.name);
                let name = if crate::junk::is_junk(name) {
                    format!("{} (junk)", member.name)
                } else {
                    member.name.clone()
                };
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
                    name
                )?;
            }
        }
        Display::Human => write_human_list(&members)?,
        Display::Tree => write_tree(&members, depth)?,
        Display::Json => {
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
    if let Some(summary) = summary {
        eprintln!("{summary}");
    }
    Ok(Outcome::Success)
}

/// What `list_format` actually draws.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Display {
    Names,
    Tsv,
    Human,
    Tree,
    Json,
}

/// A listing a person can read (U13): modes, right-aligned sizes in the S8
/// style, local time, and symlink targets. Control bytes in names are
/// escaped — unlike the TSV form, which stays byte-identical.
fn write_human_list(members: &[ListMember]) -> Result<(), Error> {
    let width = members
        .iter()
        .map(|m| crate::stats::fmt_bytes(m.logical_size).len())
        .max()
        .unwrap_or(0);
    let mut out = io::stdout().lock();
    for m in members {
        let mut name = crate::error::safe_message(&m.name);
        if crate::junk::is_junk(Path::new(&m.name)) {
            name.push_str(" (junk)");
        }
        if let Some(target) = &m.link_target {
            name.push_str(" → ");
            name.push_str(&crate::error::safe_message(target));
        }
        writeln!(
            out,
            "{}  {:>width$}  {}  {}",
            human_mode(&m.member_type, m.mode),
            crate::stats::fmt_bytes(m.logical_size),
            m.mtime
                .map_or_else(|| "????-??-?? ??:??".to_string(), local_time),
            name,
            width = width,
        )?;
    }
    Ok(())
}

/// `-rw-r--r--`: the type letter plus the nine permission bits, with
/// setuid/setgid/sticky honored. An unknown mode reads as no permissions
/// rather than inventing any.
fn human_mode(member_type: &str, mode: Option<u32>) -> String {
    let ty = match member_type {
        "directory" => 'd',
        "symlink" => 'l',
        _ => '-',
    };
    let bits = mode.unwrap_or(0);
    let mut out = String::with_capacity(10);
    out.push(ty);
    out.push_str(&rwx(bits, 0o400, 0o200, 0o100, bits & 0o4000 != 0, 's'));
    out.push_str(&rwx(bits, 0o040, 0o020, 0o010, bits & 0o2000 != 0, 's'));
    out.push_str(&rwx(bits, 0o004, 0o002, 0o001, bits & 0o1000 != 0, 't'));
    out
}

fn rwx(bits: u32, r: u32, w: u32, x: u32, special: bool, special_char: char) -> String {
    let mut s = String::with_capacity(3);
    s.push(if bits & r != 0 { 'r' } else { '-' });
    s.push(if bits & w != 0 { 'w' } else { '-' });
    match (bits & x != 0, special) {
        (true, true) => s.push(special_char),
        (true, false) => s.push('x'),
        (false, true) => s.push(special_char.to_ascii_uppercase()),
        (false, false) => s.push('-'),
    }
    s
}

/// Local time as `2026-09-02 19:22`. Falls back to UTC when the zone cannot
/// be read rather than failing the listing.
fn local_time(epoch: i64) -> String {
    use time::{OffsetDateTime, UtcOffset};
    let utc = match OffsetDateTime::from_unix_timestamp(epoch) {
        Ok(utc) => utc,
        Err(_) => return "????-??-?? ??:??".to_string(),
    };
    let offset = UtcOffset::current_local_offset().unwrap_or(UtcOffset::UTC);
    let local = utc.to_offset(offset);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        local.year(),
        u8::from(local.month()),
        local.day(),
        local.hour(),
        local.minute(),
    )
}

/// One node of the `--tree` view. Intermediate directories are synthesized:
/// archives often omit them, but the tree cannot show `a/b.txt` without `a/`.
struct TreeNode {
    name: String,
    children: Vec<TreeNode>,
    is_dir: bool,
    /// Own logical size (files; zero for directories).
    size: u64,
    link_target: Option<String>,
    junk: bool,
}

impl TreeNode {
    fn new(name: String, full_path: &Path) -> Self {
        Self {
            name,
            children: Vec::new(),
            is_dir: false,
            size: 0,
            link_target: None,
            junk: crate::junk::is_junk(full_path),
        }
    }

    /// Recursive non-directory member count and their summed logical size:
    /// the per-directory totals.
    fn totals(&self) -> (u64, u64) {
        let mut entries = 0u64;
        let mut bytes = 0u64;
        for child in &self.children {
            if child.is_dir {
                let (n, b) = child.totals();
                entries += n;
                bytes += b;
            } else {
                entries += 1;
                bytes += child.size;
            }
        }
        (entries, bytes)
    }
}

fn write_tree(members: &[ListMember], depth: Option<usize>) -> Result<(), Error> {
    let mut roots: Vec<TreeNode> = Vec::new();
    for m in members {
        let mut path = PathBuf::new();
        let mut level = &mut roots;
        // Walk (or grow) one node per component; the leaf carries the
        // member itself.
        let components: Vec<&str> = m.name.split('/').collect();
        for (index, component) in components.iter().enumerate() {
            path.push(component);
            let last = index + 1 == components.len();
            let node = tree_child(level, component, &path);
            if last {
                node.is_dir = m.member_type == "directory";
                node.size = m.logical_size;
                node.link_target.clone_from(&m.link_target);
                node.junk = crate::junk::is_junk(Path::new(&m.name));
            } else {
                node.is_dir = true;
            }
            level = &mut node.children;
        }
    }
    let mut out = io::stdout().lock();
    render_tree_level(&roots, 1, depth.unwrap_or(usize::MAX), &mut out)?;
    Ok(())
}

/// Find-or-grow one tree level's child. Split out so the immutable scan
/// and the push do not overlap in one borrow.
fn tree_child<'a>(level: &'a mut Vec<TreeNode>, name: &str, full_path: &Path) -> &'a mut TreeNode {
    let position = level.iter().position(|n| n.name == name);
    let index = match position {
        Some(i) => i,
        None => {
            level.push(TreeNode::new(name.to_string(), full_path));
            level.len() - 1
        }
    };
    &mut level[index]
}

fn render_tree_level(
    nodes: &[TreeNode],
    level: usize,
    max: usize,
    out: &mut impl Write,
) -> Result<(), Error> {
    for node in nodes {
        let mut label = crate::error::safe_message(&node.name);
        if let Some(target) = &node.link_target {
            label.push_str(" → ");
            label.push_str(&crate::error::safe_message(target));
        }
        if node.junk {
            label.push_str(" (junk)");
        }
        if node.is_dir {
            let (entries, bytes) = node.totals();
            writeln!(
                out,
                "{}{}/ ({} {}, {})",
                "  ".repeat(level - 1),
                label,
                crate::stats::fmt_count(entries),
                if entries == 1 { "entry" } else { "entries" },
                crate::stats::fmt_bytes(bytes),
            )?;
            if level < max {
                render_tree_level(&node.children, level + 1, max, &mut *out)?;
            }
        } else {
            writeln!(
                out,
                "{}{} ({})",
                "  ".repeat(level - 1),
                label,
                crate::stats::fmt_bytes(node.size),
            )?;
        }
    }
    Ok(())
}

/// One top-level entry: U13's `--depth 1` shape as data, shared by the
/// dry-run block, the unpack preflight, and the JSON plan.
#[derive(Debug, Clone)]
pub struct TopEntry {
    pub name: String,
    pub is_dir: bool,
    pub entries: u64,
    pub bytes: u64,
    pub junk: bool,
}

/// What `xc unpack --dry-run` (and the TTY preflight) reports before
/// anything lands: inventory, junk, and conflicts under the current
/// policy. Everything is selection-aware — the preview shows what this
/// run would do, not the whole archive.
#[derive(Debug, Clone, Default)]
pub struct ExtractPreview {
    pub tops: Vec<TopEntry>,
    pub junk_members: u64,
    pub junk_kinds: u8,
    pub conflicts: Vec<String>,
    pub conflicts_hidden: usize,
}

impl ExtractPreview {
    /// The real-run preflight shows the block only for multi-top archives
    /// or when something conflicts; a clean single top needs no preview.
    pub fn show_in_preflight(&self) -> bool {
        self.tops.len() > 1 || !self.conflicts.is_empty() || self.conflicts_hidden > 0
    }
}

/// One member as the preview sees it: the validated raw and normalized
/// names (stripping reads the raw one, exactly like extraction), plus
/// what conflicts and totals need.
struct PreviewMember {
    raw: PathBuf,
    name: PathBuf,
    size: u64,
    dir: bool,
    link: bool,
    mtime: Option<std::time::SystemTime>,
}

fn collect_preview_members(
    archive: &Path,
    password: Option<&crate::password::Secret>,
) -> Result<Vec<PreviewMember>, Error> {
    let (_, opened) = open::open(archive, None)?;
    let mut members = Vec::new();
    match opened {
        Opened::Tar(reader, _volume) => {
            let reader = std::io::BufReader::with_capacity(1 << 20, reader);
            let mut archive_reader = ::tar::Archive::new(reader);
            for entry in archive_reader
                .entries()
                .map_err(|e| Error::corrupt(e.to_string()))?
            {
                let mut entry = entry.map_err(|e| Error::corrupt(e.to_string()))?;
                if super::extract::is_tar_metadata(entry.header().entry_type()) {
                    continue;
                }
                let raw = path_from_bytes(&entry.path_bytes());
                if sanitize::is_archive_root_name(&raw) {
                    if !entry.header().entry_type().is_dir() {
                        return Err(Error::unsafe_path(&raw, "empty path"));
                    }
                    continue;
                }
                // A10: resolve sparse wrappers to the logical member, as
                // extraction does.
                let (member_rel, display_size): (PathBuf, u64) =
                    match super::extract::pax_sparse_member(&mut entry)? {
                        Some(sparse) => (sparse.name.clone(), sparse.realsize),
                        None => {
                            let size = entry.size();
                            (raw, size)
                        }
                    };
                let name = sanitize::normalize_member(&member_rel)?;
                let ty = entry.header().entry_type();
                members.push(PreviewMember {
                    raw: member_rel,
                    name,
                    size: display_size,
                    dir: ty.is_dir(),
                    link: ty.is_symlink() || ty.is_hard_link(),
                    mtime: super::extract::tar_mtime(&entry),
                });
            }
        }
        Opened::Raw(..) => {}
        Opened::Zip(spool) => {
            let path = spool.as_deref().unwrap_or(archive);
            let input = File::open(path).map_err(|e| Error::io_path(path, e))?;
            let mut reader = ::zip::ZipArchive::new(input)
                .map_err(|e| Error::corrupt(format!("{}: {e}", archive.display())))?;
            for index in 0..reader.len() {
                // A8: the preview needs names, sizes and kinds, all of which
                // live in the central directory. `by_index` would decrypt,
                // so an encrypted archive that extracts fine failed here —
                // on every TTY and every dry run. Raw metadata needs no
                // password, and a genuinely missing one is still reported
                // by the validation pass that follows.
                let entry = reader
                    .by_index_raw(index)
                    .map_err(|e| Error::corrupt(format!("{}: {e}", archive.display())))?;
                let stored = PathBuf::from(entry.name().replace('\\', "/"));
                if sanitize::is_archive_root_name(&stored) {
                    if !entry.is_dir() {
                        return Err(Error::unsafe_path(&stored, "empty path"));
                    }
                    continue;
                }
                let name = sanitize::normalize_member(&stored)?;
                members.push(PreviewMember {
                    raw: stored,
                    name,
                    size: entry.size(),
                    dir: entry.is_dir(),
                    link: entry.is_symlink(),
                    mtime: entry
                        .last_modified()
                        .and_then(|t| time::OffsetDateTime::try_from(t).ok())
                        .map(std::time::SystemTime::from),
                });
            }
        }
        Opened::SevenZ(spool) => {
            let path = spool.as_deref().unwrap_or(archive);
            // A8: 7z can encrypt the header itself, so the preview cannot
            // read names without the password the run was given.
            let secret = password
                .map(|secret| sevenz_rust2::Password::new(secret.as_str()))
                .unwrap_or_else(sevenz_rust2::Password::empty);
            let reader = sevenz_rust2::ArchiveReader::open(path, secret)
                .map_err(|e| Error::corrupt(format!("{}: {e}", archive.display())))?;
            for entry in &reader.archive().files {
                if entry.is_anti_item {
                    continue;
                }
                let stored = PathBuf::from(entry.name.replace('\\', "/"));
                if sanitize::is_archive_root_name(&stored) {
                    if !entry.is_directory {
                        return Err(Error::unsafe_path(&stored, "empty path"));
                    }
                    continue;
                }
                let name = sanitize::normalize_member(&stored)?;
                members.push(PreviewMember {
                    raw: stored,
                    name,
                    size: entry.size,
                    dir: entry.is_directory,
                    link: false,
                    mtime: entry
                        .has_last_modified_date
                        .then(|| std::time::SystemTime::from(entry.last_modified_date)),
                });
            }
        }
        #[cfg(feature = "rar")]
        Opened::Rar(spool) => {
            for (name, size, is_dir) in super::rar::members(spool.as_deref().unwrap_or(archive))? {
                members.push(PreviewMember {
                    raw: name.clone(),
                    name,
                    size,
                    dir: is_dir,
                    link: false,
                    mtime: None,
                });
            }
        }
    }
    Ok(members)
}

/// What this unpack would do, computed without writing anything (U14).
/// Names are validated like the read paths validate them, so an unsafe
/// archive fails here exactly as it would fail there.
pub fn preview_extract(job: &crate::plan::Job) -> Result<ExtractPreview, Error> {
    use crate::plan::Kind;
    let (archive, dest_dir) = match &job.kind {
        Kind::Extract { archive, dest_dir } => (archive.clone(), dest_dir.clone()),
        _ => {
            return Err(Error::usage(
                "internal error: preview called without extract job",
            ));
        }
    };
    // U14/A7: the preview must resolve the archive and the destination the
    // way extraction will — which means honoring `-C` — but it must not
    // leave the process there. `extract::chdir` runs afterwards on the same
    // `job`, and a *relative* `-C` applied twice resolves to a directory
    // that does not exist: `xc -x -C sub archive` failed with
    // "sub: No such file or directory" on every TTY and dry run.
    job.enter_directory()?;
    let password = job.password()?;
    let members = collect_preview_members(&archive, password.as_ref())?;
    let mut tops: std::collections::HashMap<String, TopEntry> = Default::default();
    let mut order: Vec<String> = Vec::new();
    let mut preview = ExtractPreview::default();
    for m in &members {
        if is_bookkeeping(&m.name) {
            continue;
        }
        // Selection first: the preview shows what this run would do.
        if job.selection.decision(&m.name) != crate::selection::Decision::Include {
            continue;
        }
        // Junk fold (U12): what would ride along, and in what kinds.
        let mask = crate::junk::kinds(&m.name);
        if mask != 0 {
            preview.junk_members += 1;
            preview.junk_kinds |= mask;
        }
        // Tops fold: first-component groups with recursive file totals.
        let top = m
            .name
            .components()
            .next()
            .map(|c| c.as_os_str().to_string_lossy().into_owned());
        if let Some(top) = top {
            let entry = tops.entry(top.clone()).or_insert_with(|| {
                order.push(top.clone());
                TopEntry {
                    name: top.clone(),
                    is_dir: false,
                    entries: 0,
                    bytes: 0,
                    junk: crate::junk::is_junk(Path::new(&top)),
                }
            });
            if m.name == Path::new(&top) {
                entry.is_dir = m.dir;
            } else {
                entry.is_dir = true;
            }
            if !m.dir {
                entry.entries += 1;
                entry.bytes = entry.bytes.saturating_add(m.size);
            }
        }
        // Conflict fold: the final path under the current policy, with
        // the strip applied exactly as extraction applies it.
        let rel = super::smart::apply_strip(&m.raw, &m.name, job.strip_components)?;
        let Some(rel) = rel else { continue };
        let incoming = if m.dir {
            super::extract::IncomingKind::Directory
        } else if m.link {
            super::extract::IncomingKind::Link
        } else {
            super::extract::IncomingKind::File
        };
        let final_path = dest_dir.join(&rel);
        match super::extract::decide_conflict_policy(
            &final_path,
            incoming,
            m.mtime,
            job.conflict_policy,
        ) {
            Ok(super::extract::ConflictAction::Write) => {}
            Ok(super::extract::ConflictAction::Skip { reason }) => {
                push_conflict(&mut preview, format!("{}: {reason}", rel.display()));
            }
            Ok(super::extract::ConflictAction::Replace) => {
                push_conflict(
                    &mut preview,
                    format!("{}: would replace (--keep-existing keeps)", rel.display()),
                );
            }
            Err(e) => push_conflict(&mut preview, e.to_string()),
        }
    }
    preview.tops = order
        .into_iter()
        .filter_map(|name| tops.remove(&name))
        .collect();
    Ok(preview)
}

/// At most ten conflict lines; the rest is a count, not a flood.
fn push_conflict(preview: &mut ExtractPreview, line: String) {
    if preview.conflicts.len() < 10 {
        preview.conflicts.push(line);
    } else {
        preview.conflicts_hidden += 1;
    }
}

fn is_bookkeeping(name: &Path) -> bool {
    name == Path::new(crate::manifest::MEMBER_NAME)
        || name == Path::new(crate::manifest::SIGNATURE_MEMBER_NAME)
}

/// Render the TTY block: tops in U13's `--depth 1` shape, the junk
/// summary, and the conflicts under the current policy.
pub fn render_preview_block(preview: &ExtractPreview, job: &crate::plan::Job) -> String {
    let mut out = String::from("xc: top-level entries:\n");
    for top in &preview.tops {
        let mut label = crate::error::safe_message(&top.name);
        if top.junk {
            label.push_str(" (junk)");
        }
        if top.is_dir {
            out.push_str(&format!(
                "{}/ ({} {}, {})\n",
                label,
                crate::stats::fmt_count(top.entries),
                if top.entries == 1 { "entry" } else { "entries" },
                crate::stats::fmt_bytes(top.bytes),
            ));
        } else {
            out.push_str(&format!(
                "{} ({})\n",
                label,
                crate::stats::fmt_bytes(top.bytes),
            ));
        }
    }
    if preview.junk_members > 0 {
        out.push_str(&format!(
            "xc: junk: {} OS-junk {} ({}) — --no-junk drops them\n",
            crate::stats::fmt_count(preview.junk_members),
            if preview.junk_members == 1 {
                "file"
            } else {
                "files"
            },
            crate::junk::JunkKind::labels(preview.junk_kinds).join(", "),
        ));
    } else {
        out.push_str("xc: junk: no OS-junk members\n");
    }
    if !preview.conflicts.is_empty() || preview.conflicts_hidden > 0 {
        out.push_str(&format!(
            "xc: conflicts ({}):\n",
            job.conflict_policy.as_str()
        ));
        for line in &preview.conflicts {
            out.push_str(&format!("  {line}\n"));
        }
        if preview.conflicts_hidden > 0 {
            out.push_str(&format!("  … and {} more\n", preview.conflicts_hidden));
        }
    }
    out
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
        let Some(name) = normalize_tar_name(&entry)? else {
            continue;
        };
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
        if super::extract::is_tar_metadata(ty) {
            continue;
        }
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
        let name = match normalize_tar_name(&entry)? {
            Some(name) => name,
            // U8: the archive's own root is not a line in the listing.
            None => continue,
        };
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
        // U8: the archive's own root is bookkeeping, not a member.
        // `validate_archive` above already refused a non-directory by
        // this name, so anything root-like here is the root directory.
        if sanitize::is_archive_root_name(Path::new(&entry.name().replace('\\', "/"))) {
            continue;
        }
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
        // U8: the archive's own root is not a line in the listing (see
        // `inspect_zip` for why root-like here means the root directory).
        if sanitize::is_archive_root_name(Path::new(&entry.name().replace('\\', "/"))) {
            continue;
        }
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

fn inspect_sevenz(
    path: &Path,
    password: Option<&crate::password::Secret>,
    report: &mut InfoReport,
) -> Result<(), Error> {
    // A 7z whose header is encrypted cannot be opened at all without the
    // password, so an embedder gets to supply one. `xc info` still passes
    // `None`, which keeps its message for an encrypted archive exactly what it
    // was.
    let key = password
        .map(|secret| sevenz_rust2::Password::new(secret.as_str()))
        .unwrap_or_else(sevenz_rust2::Password::empty);
    report.encrypted = password.is_some();
    let reader =
        sevenz_rust2::ArchiveReader::open(path, key).map_err(|e| super::sz_password(path, e))?;
    super::sevenzip::validate_archive(&reader)?;
    for entry in &reader.archive().files {
        if entry.is_anti_item {
            report
                .warnings
                .push("7z anti-item omitted from totals".to_string());
            continue;
        }
        // U8: the archive's own root is bookkeeping, not a member.
        // `validate_archive` above already refused a non-directory by
        // this name, so anything root-like here is the root directory.
        if sanitize::is_archive_root_name(Path::new(&entry.name.replace('\\', "/"))) {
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
        // U8: the archive's own root is not a line in the listing (see
        // `inspect_sevenz` for why root-like here means the root directory).
        if sanitize::is_archive_root_name(Path::new(&entry.name.replace('\\', "/"))) {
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

fn normalize_tar_name<R: Read>(entry: &::tar::Entry<'_, R>) -> Result<Option<String>, Error> {
    if super::extract::is_tar_metadata(entry.header().entry_type()) {
        return Ok(None);
    }
    let raw = path_from_bytes(&entry.path_bytes());
    // U8: the archive's own root is bookkeeping, not a member to report.
    match sanitize::normalize_member_or_root(&raw)? {
        sanitize::RootOrMember::Root if entry.header().entry_type().is_dir() => Ok(None),
        sanitize::RootOrMember::Root => Err(Error::unsafe_path(&raw, "empty path")),
        sanitize::RootOrMember::Member(rel) => Ok(Some(rel.display().to_string())),
    }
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
