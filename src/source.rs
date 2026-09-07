//! Walk sources in deterministic order. The walk itself is single-threaded;
//! parallelism lives in the encoder.

use crate::error::Error;
use globset::{Glob, GlobSet, GlobSetBuilder};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use walkdir::WalkDir;

pub struct WalkOptions<'a> {
    pub dereference: bool,
    pub exclude: &'a [String],
    pub exclude_from: &'a [PathBuf],
    /// A partial archive is the explicit compatibility mode. Normal creates
    /// fail at the first walker error instead of silently omitting a path.
    pub allow_partial: bool,
    /// Filter OS junk (U12): `.DS_Store`, `._*` sidecars, `__MACOSX/`,
    /// `Thumbs.db`, `desktop.ini`, `.Spotlight-V100`, `.Trashes`. Checked
    /// after the user's own excludes, so theirs win the attribution, and
    /// counted separately so the receipt can name what the policy caught.
    pub junk: bool,
}

#[derive(Debug, Clone)]
pub struct SourceSnapshot {
    file_type: fs::FileType,
    len: u64,
    modified: Option<SystemTime>,
    #[cfg(unix)]
    dev: u64,
    #[cfg(unix)]
    ino: u64,
    /// How many directory entries point at this inode, captured with the rest
    /// of the metadata rather than by a second `stat`. Read only through
    /// [`SourceSnapshot::hard_link_id`], to tell a file that *might* be shared
    /// from one that cannot be.
    #[cfg(unix)]
    nlink: u64,
}

/// Identity for the A7 "source changed while it was being archived" check.
///
/// Written out rather than derived so that `nlink` stays out of it: giving the
/// file a second name elsewhere in the filesystem changes the link count
/// without changing a byte of what is being archived, and that must not abort
/// the pack. Every other field is part of the comparison — a new one belongs
/// here deliberately.
impl PartialEq for SourceSnapshot {
    fn eq(&self, other: &Self) -> bool {
        #[cfg(unix)]
        if self.dev != other.dev || self.ino != other.ino {
            return false;
        }
        self.file_type == other.file_type
            && self.len == other.len
            && self.modified == other.modified
    }
}

impl Eq for SourceSnapshot {}

impl SourceSnapshot {
    pub fn capture(path: &Path) -> Result<Self, Error> {
        let meta = fs::symlink_metadata(path).map_err(|e| Error::io_path(path, e))?;
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Ok(Self {
            file_type: meta.file_type(),
            len: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            dev: meta.dev(),
            #[cfg(unix)]
            ino: meta.ino(),
            #[cfg(unix)]
            nlink: meta.nlink(),
        })
    }

    /// Build a snapshot from metadata already in hand.
    ///
    /// Lets a caller that has opened the file verify against `fstat` on that
    /// descriptor instead of re-`stat`ing the path — fewer syscalls, and not
    /// subject to the path being swapped between the check and the read.
    pub fn from_metadata(meta: &fs::Metadata) -> Self {
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Self {
            file_type: meta.file_type(),
            len: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            dev: meta.dev(),
            #[cfg(unix)]
            ino: meta.ino(),
            #[cfg(unix)]
            nlink: meta.nlink(),
        }
    }

    /// Size recorded during the walk. Avoids a `stat` for callers that only
    /// need a size for reporting.
    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_file(&self) -> bool {
        self.file_type.is_file()
    }

    pub fn file_type(&self) -> fs::FileType {
        self.file_type
    }

    pub fn verify(&self, path: &Path) -> Result<(), Error> {
        let now = Self::capture(path)?;
        self.compare(path, &now)
    }

    /// Verify against metadata the caller already has, typically from `fstat`
    /// on the descriptor the data is being read through.
    pub fn verify_metadata(&self, path: &Path, meta: &fs::Metadata) -> Result<(), Error> {
        self.compare(path, &Self::from_metadata(meta))
    }

    fn compare(&self, path: &Path, now: &Self) -> Result<(), Error> {
        if self != now {
            return Err(Error::io_path(
                path,
                io::Error::other("source changed while it was being archived"),
            ));
        }
        Ok(())
    }

    /// Capture the metadata of the file `path` *follows* (A11 `--links
    /// dereference`). Unlike [`SourceSnapshot::capture`] this opens through a
    /// symlink, so a link expanded at write time is verified against its
    /// target rather than the link itself.
    pub fn capture_followed(path: &Path) -> Result<Self, Error> {
        let meta = fs::metadata(path).map_err(|e| Error::io_path(path, e))?;
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Ok(Self {
            file_type: meta.file_type(),
            len: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            dev: meta.dev(),
            #[cfg(unix)]
            ino: meta.ino(),
            #[cfg(unix)]
            nlink: meta.nlink(),
        })
    }

    /// Inode identity, but only for a file that could have more than one name.
    ///
    /// `None` for a file with a single link, because the only reason to ask is
    /// to charge shared data once and a file with one name is never shared.
    /// Keeping those out of the caller's table is what stops it growing to one
    /// entry per file on a large tree. `None` off unix too: the tar writer
    /// emits link headers only there, so everywhere else each name really does
    /// carry its own copy of the data.
    pub fn hard_link_id(&self) -> Option<(u64, u64)> {
        #[cfg(unix)]
        {
            (self.file_type.is_file() && self.nlink > 1).then_some((self.dev, self.ino))
        }
        #[cfg(not(unix))]
        {
            None
        }
    }
}

/// Read a regular file to an unlinked temporary file and verify the snapshot
/// when the source read completes. Container writers only start the member
/// after this succeeds, which keeps `--allow-partial` archives well-formed.
pub fn spool_regular_file(path: &Path, snapshot: &SourceSnapshot) -> Result<File, Error> {
    snapshot.verify(path)?;
    let mut input = File::open(path).map_err(|e| Error::io_path(path, e))?;
    let mut spool = tempfile::tempfile().map_err(Error::Io)?;
    io::copy(&mut input, &mut spool).map_err(|e| Error::io_path(path, e))?;
    snapshot.verify(path)?;
    spool.seek(SeekFrom::Start(0)).map_err(Error::Io)?;
    Ok(spool)
}

#[derive(Debug, Clone)]
pub struct SourceEntry {
    /// Path to read from disk.
    pub src: PathBuf,
    /// Name stored in the archive. Never lossy-converted.
    pub name: PathBuf,
    /// Identity and metadata captured while walking. Writers validate this
    /// before and after consuming source data.
    pub snapshot: SourceSnapshot,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct EntryCounts {
    pub files: u64,
    pub dirs: u64,
    pub symlinks: u64,
    pub total: u64,
}

/// What the pack walk measured, for the receipt at the end of the run: the
/// logical input, the entry split, and what the OS-junk filter caught.
#[derive(Debug, Default, Clone, Copy)]
pub struct PackSummary {
    pub logical_bytes: u64,
    pub counts: EntryCounts,
    pub junk: JunkReport,
}

#[derive(Debug)]
pub struct Walked {
    pub entries: Vec<SourceEntry>,
    pub skipped: u32,
    pub excluded: u64,
    /// What the OS-junk filter caught (U12), with a sample for the receipt.
    pub junk: JunkReport,
}

/// What the OS-junk filter caught on the way past.
#[derive(Debug, Default, Clone, Copy)]
pub struct JunkReport {
    /// Entries left out by the junk policy (never user excludes).
    pub count: u64,
    /// Sample for the receipt: the first match's label.
    pub sample: &'static str,
    /// Every match shared the sample label.
    pub uniform: bool,
}

impl JunkReport {
    fn note(&mut self, sample: &'static str) {
        if self.count == 0 {
            self.sample = sample;
            self.uniform = true;
        } else if self.sample != sample {
            self.uniform = false;
        }
        self.count += 1;
    }

    /// Short receipt fragment, or empty when nothing was left out.
    /// `left out 1 .DS_Store`; mixed kinds stay honest with a plain count.
    pub fn receipt_fragment(&self) -> Option<String> {
        if self.count == 0 {
            return None;
        }
        Some(if self.uniform {
            format!("left out {} {}", self.count, self.sample)
        } else {
            format!("left out {} OS-junk files", self.count)
        })
    }
}

/// Read a byte-preserving source list without loading the entire file into
/// memory.  `PathBuf`/`OsString` retain names which are not valid UTF-8 on
/// Unix; the delimiter is the only byte which cannot occur in a record.
pub fn read_file_list(
    path: &Path,
    null_delimited: bool,
    verbatim: bool,
) -> Result<Vec<PathBuf>, Error> {
    if path == Path::new("-") {
        let stdin = io::stdin();
        return read_file_list_from(BufReader::new(stdin.lock()), path, null_delimited, verbatim);
    }
    let file = File::open(path).map_err(|e| Error::io_path(path, e))?;
    read_file_list_from(BufReader::new(file), path, null_delimited, verbatim)
}

fn read_file_list_from<R: BufRead>(
    mut reader: R,
    source: &Path,
    null_delimited: bool,
    verbatim: bool,
) -> Result<Vec<PathBuf>, Error> {
    let delimiter = if null_delimited { 0 } else { b'\n' };
    let mut record = Vec::new();
    let mut paths = Vec::new();
    let mut list_directory = PathBuf::new();
    let mut expect_directory = false;
    loop {
        record.clear();
        let bytes = reader
            .read_until(delimiter, &mut record)
            .map_err(|e| Error::io_path(source, e))?;
        if bytes == 0 {
            break;
        }
        if record.last() == Some(&delimiter) {
            record.pop();
        }
        if !null_delimited && record.last() == Some(&b'\r') {
            record.pop();
        }
        if record.is_empty() {
            continue;
        }
        let path = path_from_bytes(&record);
        if !verbatim && !null_delimited {
            if expect_directory {
                list_directory = path;
                expect_directory = false;
                continue;
            }
            if path == Path::new("-C") {
                expect_directory = true;
                continue;
            }
            if let Some(directory) = path.to_str().and_then(|value| value.strip_prefix("-C"))
                && !directory.is_empty()
            {
                list_directory = PathBuf::from(directory);
                continue;
            }
        }
        if !list_directory.as_os_str().is_empty() && path.is_relative() {
            paths.push(list_directory.join(path));
        } else {
            paths.push(path);
        }
    }
    if expect_directory {
        return Err(Error::usage(format!(
            "source list '{}' ends with -C without a directory",
            source.display()
        )));
    }
    Ok(paths)
}

/// Whether a walk error is the kernel refusing to follow a symlink cycle.
///
/// `walkdir`'s own `loop_ancestor` catches the cycles it can see; this catches
/// the ones the kernel refuses first. `ELOOP` has no Windows equivalent, so
/// there the message check and `loop_ancestor` are the whole answer -- the
/// same two conditions unix has always had, minus the errno.
fn is_symlink_loop(error: &io::Error) -> bool {
    #[cfg(unix)]
    if error.raw_os_error() == Some(libc::ELOOP) {
        return true;
    }
    error.to_string().contains("symbolic link")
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

pub fn walk(sources: &[PathBuf], opts: &WalkOptions<'_>) -> Result<Walked, Error> {
    let exclude = exclude_set(opts.exclude, opts.exclude_from)?;
    let mut entries = Vec::new();
    let mut skipped = 0u32;
    let mut excluded = 0u64;
    let mut junk = JunkReport::default();

    for source in sources {
        let meta = match fs::symlink_metadata(source) {
            Ok(meta) => meta,
            Err(error) if opts.allow_partial => {
                eprintln!("xc: {}: {error}", source.display());
                skipped += 1;
                continue;
            }
            Err(error) => return Err(Error::io_path(source, error)),
        };
        if meta.is_symlink() && !opts.dereference {
            let name = archive_name(source, source);
            match filter_name(&exclude, opts.junk, &name) {
                Filter::Keep => {
                    entries.push(SourceEntry {
                        src: source.clone(),
                        name,
                        snapshot: SourceSnapshot::capture(source)?,
                    });
                }
                Filter::UserExcluded => excluded += 1,
                Filter::Junk(sample) => junk.note(sample),
            }
            continue;
        }

        let walker = WalkDir::new(source)
            .follow_links(opts.dereference)
            .sort_by_file_name();

        for item in walker {
            match item {
                Ok(ent) => {
                    let src = ent.path().to_path_buf();
                    let name = archive_name(source, &src);
                    match filter_name(&exclude, opts.junk, &name) {
                        Filter::Keep => {}
                        Filter::UserExcluded => {
                            excluded += 1;
                            continue;
                        }
                        Filter::Junk(sample) => {
                            junk.note(sample);
                            continue;
                        }
                    }
                    let snapshot = match SourceSnapshot::capture(&src) {
                        Ok(snapshot) => snapshot,
                        Err(err) if opts.allow_partial => {
                            eprintln!("xc: {}: {err}", src.display());
                            skipped += 1;
                            continue;
                        }
                        Err(err) => return Err(err),
                    };
                    entries.push(SourceEntry {
                        src,
                        name,
                        snapshot,
                    });
                }
                Err(err) => {
                    let path = err
                        .path()
                        .map(Path::to_path_buf)
                        .unwrap_or_else(|| source.clone());
                    if err.loop_ancestor().is_some() || err.io_error().is_some_and(is_symlink_loop)
                    {
                        return Err(Error::usage(format!(
                            "{}: symlink cycle detected (pass without --dereference to store the links)",
                            path.display()
                        )));
                    }
                    let io_err = err
                        .into_io_error()
                        .unwrap_or_else(|| io::Error::other("walk error"));
                    if opts.allow_partial {
                        eprintln!("xc: {}: {io_err}", path.display());
                        skipped += 1;
                    } else {
                        return Err(Error::io_path(path, io_err));
                    }
                }
            }
        }
    }

    entries.sort_by(|a, b| a.name.as_os_str().cmp(b.name.as_os_str()));
    let mut names = std::collections::HashSet::with_capacity(entries.len());
    for entry in &entries {
        if !names.insert(entry.name.clone()) {
            return Err(Error::usage(format!(
                "duplicate archive member name '{}' from source list",
                entry.name.display()
            )));
        }
    }
    if opts.junk && junk.count > 0 && entries.iter().all(|e| e.snapshot.file_type().is_dir()) {
        return Err(only_junk_error(&junk));
    }
    Ok(Walked {
        entries,
        skipped,
        excluded,
        junk,
    })
}

/// Visit sources in walk order without retaining the complete member list.
/// This is used by streaming tar creation so the first file can be written
/// before a large tree has been completely enumerated.
pub fn walk_stream<F>(
    sources: &[PathBuf],
    opts: &WalkOptions<'_>,
    mut visit: F,
) -> Result<(u32, u64, JunkReport), Error>
where
    F: FnMut(SourceEntry) -> Result<(), Error>,
{
    let exclude = exclude_set(opts.exclude, opts.exclude_from)?;
    let mut names = std::collections::HashSet::new();
    let mut skipped = 0u32;
    let mut excluded = 0u64;
    let mut junk = JunkReport::default();
    let mut visited = 0u64;
    for source in sources {
        let meta = match fs::symlink_metadata(source) {
            Ok(meta) => meta,
            Err(error) if opts.allow_partial => {
                eprintln!("xc: {}: {error}", source.display());
                skipped += 1;
                continue;
            }
            Err(error) => return Err(Error::io_path(source, error)),
        };
        if meta.is_symlink() && !opts.dereference {
            let name = archive_name(source, source);
            match filter_name(&exclude, opts.junk, &name) {
                Filter::Keep => {}
                Filter::UserExcluded => {
                    excluded += 1;
                    continue;
                }
                Filter::Junk(sample) => {
                    junk.note(sample);
                    continue;
                }
            }
            if !names.insert(name.clone()) {
                return Err(Error::usage(format!(
                    "duplicate archive member name '{}' from source list",
                    name.display()
                )));
            }
            visited += 1;
            visit(SourceEntry {
                src: source.clone(),
                name,
                snapshot: SourceSnapshot::capture(source)?,
            })?;
            continue;
        }
        for item in WalkDir::new(source)
            .follow_links(opts.dereference)
            .sort_by_file_name()
        {
            match item {
                Ok(ent) => {
                    let src = ent.path().to_path_buf();
                    let name = archive_name(source, &src);
                    match filter_name(&exclude, opts.junk, &name) {
                        Filter::Keep => {}
                        Filter::UserExcluded => {
                            excluded += 1;
                            continue;
                        }
                        Filter::Junk(sample) => {
                            junk.note(sample);
                            continue;
                        }
                    }
                    if !names.insert(name.clone()) {
                        return Err(Error::usage(format!(
                            "duplicate archive member name '{}' from source list",
                            name.display()
                        )));
                    }
                    let snapshot = match SourceSnapshot::capture(&src) {
                        Ok(snapshot) => snapshot,
                        Err(error) if opts.allow_partial => {
                            eprintln!("xc: {}: {error}", src.display());
                            skipped += 1;
                            continue;
                        }
                        Err(error) => return Err(error),
                    };
                    // Only content counts toward "something to pack":
                    // directories alone are structure, not an archive (U12).
                    if !snapshot.file_type().is_dir() {
                        visited += 1;
                    }
                    visit(SourceEntry {
                        src,
                        name,
                        snapshot,
                    })?;
                }
                Err(error) => {
                    let path = error
                        .path()
                        .map(Path::to_path_buf)
                        .unwrap_or_else(|| source.clone());
                    if error.loop_ancestor().is_some()
                        || error.io_error().is_some_and(is_symlink_loop)
                    {
                        return Err(Error::usage(format!(
                            "{}: symlink cycle detected (pass without --dereference to store the links)",
                            path.display()
                        )));
                    }
                    let io_error = error
                        .into_io_error()
                        .unwrap_or_else(|| io::Error::other("walk error"));
                    if opts.allow_partial {
                        eprintln!("xc: {}: {io_error}", path.display());
                        skipped += 1;
                    } else {
                        return Err(Error::io_path(path, io_error));
                    }
                }
            }
        }
    }
    if opts.junk && visited == 0 && junk.count > 0 {
        return Err(only_junk_error(&junk));
    }
    Ok((skipped, excluded, junk))
}

fn archive_name(source: &Path, path: &Path) -> PathBuf {
    let name = if source.is_absolute() {
        let root = source
            .file_name()
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        match path.strip_prefix(source) {
            Ok(rel) if rel.as_os_str().is_empty() => root,
            Ok(rel) => root.join(rel),
            Err(_) => path.to_path_buf(),
        }
    } else {
        path.to_path_buf()
    };
    crate::archive::sanitize::archive_separators(name)
}

pub(crate) fn exclude_set(exclude: &[String], exclude_from: &[PathBuf]) -> Result<GlobSet, Error> {
    let mut patterns: Vec<String> = exclude.to_vec();
    for file in exclude_from {
        let text = fs::read_to_string(file).map_err(|e| Error::io_path(file, e))?;
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            patterns.push(line.to_string());
        }
    }
    let mut builder = GlobSetBuilder::new();
    for pattern in &patterns {
        add_glob(&mut builder, pattern)?;
    }
    builder
        .build()
        .map_err(|e| Error::usage(format!("invalid --exclude pattern: {e}")))
}

fn add_glob(builder: &mut GlobSetBuilder, pattern: &str) -> Result<(), Error> {
    let glob = Glob::new(pattern)
        .map_err(|e| Error::usage(format!("invalid --exclude pattern '{pattern}': {e}")))?;
    builder.add(glob);
    if !pattern.contains('/') && !pattern.starts_with("**") {
        let nested = format!("**/{pattern}");
        if let Ok(g) = Glob::new(&nested) {
            builder.add(g);
        }
    }
    Ok(())
}

pub(crate) fn path_excluded(set: &GlobSet, name: &Path) -> bool {
    if set.is_empty() {
        return false;
    }
    set.is_match(name)
}

/// What the source filters decide about one archive name. The user's own
/// excludes are checked first, so they win the attribution; OS junk
/// (U12) is counted separately so the receipt can name what the policy
/// caught rather than lumping it under `--exclude`.
enum Filter {
    Keep,
    UserExcluded,
    Junk(&'static str),
}

fn filter_name(exclude: &GlobSet, junk: bool, name: &Path) -> Filter {
    if path_excluded(exclude, name) {
        return Filter::UserExcluded;
    }
    if junk && let Some((_, sample)) = crate::junk::classify(name) {
        return Filter::Junk(sample);
    }
    Filter::Keep
}

/// The only-junk refusal (U12): filtering left nothing to pack, so say
/// which filter did it instead of writing an empty archive.
fn only_junk_error(junk: &JunkReport) -> Error {
    let what = if junk.uniform {
        format!(" ({})", junk.sample)
    } else {
        String::new()
    };
    Error::usage(format!(
        "nothing to pack: everything matched the OS-junk filter{what}; pass --include-junk to keep such files",
    ))
}

/// Logical input summary for B2: sum of regular file sizes (not on-disk
/// blocks), and entry counts split by type. Uses `symlink_metadata` so a
/// symlink itself is counted as a link, not its target, unless `dereference`
/// is true (then the target is counted).
pub fn summarize_walked(walked: &Walked) -> PackSummary {
    summarize_walked_linked(walked, false)
}

/// `hard_links_stored_once` says the container writes the shared data of a
/// multiply-linked inode for the first name only and gives the rest a link
/// header with no payload — tar, when `--dereference` is off. The logical
/// input then holds that data once, or the receipt reports an input the
/// archive never contained and claims a compression that never happened (U4).
/// ZIP and 7z cannot store a hard link and write every name in full, so this
/// is the writer's answer to give rather than a property of the walk.
pub fn summarize_walked_linked(walked: &Walked, hard_links_stored_once: bool) -> PackSummary {
    let mut logical_bytes = 0u64;
    let mut counts = EntryCounts::default();
    let mut charged = std::collections::HashSet::new();
    for e in &walked.entries {
        // The walk captured all of this already, with the same
        // `symlink_metadata` semantics. Re-`stat`ing every entry to count it
        // cost one syscall per file for numbers we were handed.
        let ft = e.snapshot.file_type();
        let meta = &e.snapshot;
        counts.total += 1;
        if ft.is_symlink() {
            counts.symlinks += 1;
        } else if ft.is_dir() {
            counts.dirs += 1;
        } else if ft.is_file() {
            counts.files += 1;
            let shared = hard_links_stored_once
                && meta
                    .hard_link_id()
                    .is_some_and(|inode| !charged.insert(inode));
            if !shared {
                logical_bytes += meta.len();
            }
        } else {
            // other (fifo, etc.) count as file for total but no bytes
            counts.files += 1;
        }
    }
    PackSummary {
        logical_bytes,
        counts,
        junk: walked.junk,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use tempfile::tempdir;

    #[cfg(unix)]
    #[test]
    fn logical_input_counts_shared_data_once_only_when_it_is_stored_once() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("folder");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("a.bin"), vec![3u8; 2048]).unwrap();
        fs::hard_link(root.join("a.bin"), root.join("b.bin")).unwrap();

        let walked = walk(
            std::slice::from_ref(&root),
            &WalkOptions {
                dereference: false,
                exclude: &[],
                exclude_from: &[],
                allow_partial: false,
                junk: false,
            },
        )
        .unwrap();

        // tar gives the second name a link header with no payload, so the
        // input it was handed is 2048 bytes and its ratio is honest.
        assert_eq!(
            summarize_walked_linked(&walked, true).logical_bytes,
            2048,
            "hard-linked data counted more than once"
        );
        // ZIP and 7z cannot store a hard link and write both names in full;
        // there the input really is 4096 bytes.
        assert_eq!(summarize_walked(&walked).logical_bytes, 4096);
        // Either way both names are members.
        assert_eq!(summarize_walked(&walked).counts.files, 2);
    }

    #[cfg(unix)]
    #[test]
    fn a_second_name_for_a_file_is_not_a_changed_source() {
        // A7's check is about the bytes being archived. `ln` elsewhere in the
        // filesystem changes the link count and nothing else, so it must not
        // read as "source changed while it was being archived".
        let dir = tempdir().unwrap();
        let file = dir.path().join("a.bin");
        fs::write(&file, b"payload").unwrap();
        let before = SourceSnapshot::capture(&file).unwrap();
        fs::hard_link(&file, dir.path().join("b.bin")).unwrap();
        before.verify(&file).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn hard_link_id_answers_only_for_shared_files() {
        // `hard_link_id` answers only for a file that has more than one name,
        // so a counter's table stays empty on an ordinary tree.
        let dir = tempdir().unwrap();
        let plain = dir.path().join("plain");
        fs::write(&plain, b"x").unwrap();
        assert_eq!(
            SourceSnapshot::capture(&plain).unwrap().hard_link_id(),
            None
        );

        let shared = dir.path().join("shared");
        let second = dir.path().join("shared-2");
        fs::write(&shared, b"x").unwrap();
        fs::hard_link(&shared, &second).unwrap();
        let one = SourceSnapshot::capture(&shared).unwrap();
        let two = SourceSnapshot::capture(&second).unwrap();
        assert!(one.hard_link_id().is_some());
        assert_eq!(one.hard_link_id(), two.hard_link_id());

        // A directory is not file data, whatever its link count.
        assert_eq!(
            SourceSnapshot::capture(dir.path()).unwrap().hard_link_id(),
            None
        );
    }

    #[test]
    fn walk_is_sorted_and_includes_dirs() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("folder");
        fs::create_dir_all(root.join("b")).unwrap();
        fs::create_dir_all(root.join("a")).unwrap();
        File::create(root.join("a/z.txt")).unwrap();
        File::create(root.join("a/m.txt")).unwrap();
        File::create(root.join("b/c.txt")).unwrap();

        let walked = walk(
            std::slice::from_ref(&root),
            &WalkOptions {
                dereference: false,
                exclude: &[],
                exclude_from: &[],
                allow_partial: false,
                junk: false,
            },
        )
        .unwrap();
        let names: Vec<_> = walked
            .entries
            .iter()
            .map(|e| e.name.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        // archive names are absolute-stripped to `folder/...`
        let rel: Vec<_> = walked
            .entries
            .iter()
            .map(|e| e.name.to_string_lossy().replace('\\', "/"))
            .collect();
        assert!(rel[0].ends_with("folder") || rel[0] == "folder", "{rel:?}");
        let files: Vec<_> = rel
            .iter()
            .filter(|n| n.ends_with(".txt"))
            .cloned()
            .collect();
        let mut sorted = files.clone();
        sorted.sort();
        assert_eq!(files, sorted, "{names:?}");
    }

    #[test]
    fn exclude_globs() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("folder");
        fs::create_dir(&root).unwrap();
        File::create(root.join("keep.txt")).unwrap();
        File::create(root.join("skip.log")).unwrap();
        let walked = walk(
            &[root],
            &WalkOptions {
                dereference: false,
                exclude: &["*.log".into()],
                exclude_from: &[],
                allow_partial: false,
                junk: false,
            },
        )
        .unwrap();
        let names: Vec<_> = walked
            .entries
            .iter()
            .filter_map(|e| e.name.file_name()?.to_str().map(str::to_string))
            .collect();
        assert!(names.contains(&"keep.txt".into()), "{names:?}");
        assert!(!names.contains(&"skip.log".into()), "{names:?}");
    }

    #[test]
    fn snapshot_detects_replaced_or_changed_file() {
        let dir = tempdir().unwrap();
        let file = dir.path().join("source.txt");
        fs::write(&file, b"before").unwrap();
        let snapshot = SourceSnapshot::capture(&file).unwrap();
        fs::write(&file, b"after with a different length").unwrap();
        let error = snapshot.verify(&file).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("changed while it was being archived")
        );
    }

    /// U12: the junk filter counts separately from user excludes, and the
    /// user's own excludes win the attribution when both match.
    #[test]
    fn junk_filter_counts_and_yields_to_user_excludes() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("tree");
        fs::create_dir(&root).unwrap();
        File::create(root.join("keep.txt")).unwrap();
        File::create(root.join(".DS_Store")).unwrap();
        fs::create_dir(root.join("__MACOSX")).unwrap();
        File::create(root.join("__MACOSX/real.txt")).unwrap();

        let walked = walk(
            std::slice::from_ref(&root),
            &WalkOptions {
                dereference: false,
                exclude: &[],
                exclude_from: &[],
                allow_partial: false,
                junk: true,
            },
        )
        .unwrap();
        // tree, keep.txt; junk is .DS_Store plus the __MACOSX tree.
        assert_eq!(walked.entries.len(), 2);
        assert_eq!(walked.junk.count, 3);
        assert_eq!(walked.junk.sample, ".DS_Store");
        assert!(!walked.junk.uniform);

        // A user exclude for the same name counts as excluded, not junk.
        let walked = walk(
            std::slice::from_ref(&root),
            &WalkOptions {
                dereference: false,
                exclude: &[".DS_Store".into()],
                exclude_from: &[],
                allow_partial: false,
                junk: true,
            },
        )
        .unwrap();
        assert_eq!(walked.excluded, 1);
        assert_eq!(walked.junk.count, 2);

        // Off means off: junk archives like everything else.
        let walked = walk(
            std::slice::from_ref(&root),
            &WalkOptions {
                dereference: false,
                exclude: &[],
                exclude_from: &[],
                allow_partial: false,
                junk: false,
            },
        )
        .unwrap();
        assert_eq!(walked.entries.len(), 5);
        assert_eq!(walked.junk.count, 0);
    }

    /// U12: filtering down to nothing but junk is an error naming the
    /// filter, not an empty archive — while a merely empty tree still
    /// packs (existing behavior).
    #[test]
    fn only_junk_refuses_but_empty_dirs_pack() {
        let dir = tempdir().unwrap();
        let junky = dir.path().join("junky");
        fs::create_dir(&junky).unwrap();
        File::create(junky.join(".DS_Store")).unwrap();
        let error = walk(
            std::slice::from_ref(&junky),
            &WalkOptions {
                dereference: false,
                exclude: &[],
                exclude_from: &[],
                allow_partial: false,
                junk: true,
            },
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("OS-junk filter"), "{error}");
        assert!(error.contains("--include-junk"), "{error}");

        let empty = dir.path().join("empty");
        fs::create_dir(&empty).unwrap();
        let walked = walk(
            std::slice::from_ref(&empty),
            &WalkOptions {
                dereference: false,
                exclude: &[],
                exclude_from: &[],
                allow_partial: false,
                junk: true,
            },
        )
        .unwrap();
        assert_eq!(walked.entries.len(), 1);
    }
}
