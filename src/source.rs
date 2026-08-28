//! Walk sources in deterministic order. The walk itself is single-threaded;
//! parallelism lives in the encoder.

use crate::error::Error;
use globset::{Glob, GlobSet, GlobSetBuilder};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use walkdir::WalkDir;

pub struct WalkOptions<'a> {
    pub dereference: bool,
    pub exclude: &'a [String],
    pub exclude_from: &'a [PathBuf],
}

#[derive(Debug, Clone)]
pub struct SourceEntry {
    /// Path to read from disk.
    pub src: PathBuf,
    /// Name stored in the archive. Never lossy-converted.
    pub name: PathBuf,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct EntryCounts {
    pub files: u64,
    pub dirs: u64,
    pub symlinks: u64,
    pub total: u64,
}

#[derive(Debug)]
pub struct Walked {
    pub entries: Vec<SourceEntry>,
    pub skipped: u32,
}

pub fn walk(sources: &[PathBuf], opts: &WalkOptions<'_>) -> Result<Walked, Error> {
    let exclude = exclude_set(opts.exclude, opts.exclude_from)?;
    let mut entries = Vec::new();
    let mut skipped = 0u32;

    for source in sources {
        let meta = fs::symlink_metadata(source).map_err(|e| Error::io_path(source, e))?;
        if meta.is_symlink() && !opts.dereference {
            let name = archive_name(source, source);
            if !path_excluded(&exclude, &name) {
                entries.push(SourceEntry {
                    src: source.clone(),
                    name,
                });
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
                    if path_excluded(&exclude, &name) {
                        continue;
                    }
                    entries.push(SourceEntry { src, name });
                }
                Err(err) => {
                    let path = err
                        .path()
                        .map(Path::to_path_buf)
                        .unwrap_or_else(|| source.clone());
                    if err.loop_ancestor().is_some() {
                        return Err(Error::usage(format!(
                            "{}: symlink cycle detected",
                            path.display()
                        )));
                    }
                    let io_err = err
                        .into_io_error()
                        .unwrap_or_else(|| io::Error::other("walk error"));
                    eprintln!("xc: {}: {io_err}", path.display());
                    skipped += 1;
                }
            }
        }
    }

    entries.sort_by(|a, b| a.name.as_os_str().cmp(b.name.as_os_str()));
    Ok(Walked { entries, skipped })
}

fn archive_name(source: &Path, path: &Path) -> PathBuf {
    if source.is_absolute() {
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
    }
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

/// Logical input summary for B2: sum of regular file sizes (not on-disk
/// blocks), and entry counts split by type. Uses `symlink_metadata` so a
/// symlink itself is counted as a link, not its target, unless `dereference`
/// is true (then the target is counted).
pub fn summarize_walked(walked: &Walked) -> (u64, EntryCounts) {
    let mut logical_bytes = 0u64;
    let mut counts = EntryCounts::default();
    for e in &walked.entries {
        let meta = match fs::symlink_metadata(&e.src) {
            Ok(m) => m,
            Err(_) => continue,
        };
        let ft = meta.file_type();
        counts.total += 1;
        if ft.is_symlink() {
            counts.symlinks += 1;
        } else if ft.is_dir() {
            counts.dirs += 1;
        } else if ft.is_file() {
            counts.files += 1;
            logical_bytes += meta.len();
        } else {
            // other (fifo, etc.) count as file for total but no bytes
            counts.files += 1;
        }
    }
    (logical_bytes, counts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use tempfile::tempdir;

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
}
