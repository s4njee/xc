//! Deferred source removal for xct --remove-files.
use anyhow::Result;
use cap_std::ambient_authority;
use cap_std::fs::{Dir, Metadata, MetadataExt};
use std::collections::HashSet;
use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use xc_core::entry::{Kind, Source, atime::Atime};

type Inode = (u64, u64);

fn inode(metadata: &Metadata) -> Inode {
    (metadata.dev(), metadata.ino())
}

#[derive(Clone, Copy)]
struct Stamp {
    inode: Inode,
    owner: (u32, u32),
    mode: u32,
    size: u64,
    mtime: (i64, i64),
    ctime: (i64, i64),
}

impl Stamp {
    fn new(metadata: &Metadata) -> Self {
        Self {
            inode: inode(metadata),
            owner: (metadata.uid(), metadata.gid()),
            mode: metadata.mode(),
            size: metadata.len(),
            mtime: (metadata.mtime(), metadata.mtime_nsec()),
            ctime: (metadata.ctime(), metadata.ctime_nsec()),
        }
    }

    fn matches(self, other: Self, directory: bool, removed_link: bool) -> bool {
        self.inode == other.inode
            && self.owner == other.owner
            && self.mode == other.mode
            // Removing children changes a directory's times and possibly size.
            && (directory || self.size == other.size && self.mtime == other.mtime)
            && (directory || removed_link || self.ctime == other.ctime)
    }
}

fn changed() -> io::Error {
    io::Error::other("source changed after it was scanned")
}

struct Target {
    parent: PathBuf,
    leaf: PathBuf,
    parent_inode: Inode,
    original: Stamp,
}

impl Target {
    fn new(source: &Source) -> io::Result<Self> {
        let (parent, leaf) = source
            .disk
            .file_name()
            .map_or((source.disk.as_path(), Path::new(".")), |name| {
                (xc_core::parent_of(&source.disk), Path::new(name))
            });
        let dir = Dir::open_ambient_dir(parent, ambient_authority())?;
        let meta = dir.symlink_metadata(leaf)?;
        let original = Stamp::new(&meta);
        let scanned = Stamp::new(&Metadata::from_just_metadata(source.metadata.clone()));
        let actual = if source.follow_symlinks && meta.is_symlink() {
            // The writer may follow a link outside this parent, but only
            // the original link, not its target, is eligible for unlink.
            Stamp::new(&Metadata::from_just_metadata(source.disk.metadata()?))
        } else {
            original
        };
        if !scanned.matches(actual, source.metadata.is_dir(), false) {
            return Err(changed());
        }
        Ok(Self {
            parent: parent.to_owned(),
            leaf: leaf.to_owned(),
            parent_inode: inode(&dir.dir_metadata()?),
            original,
        })
    }

    fn remove(
        &self,
        directory: bool,
        removed_links: &mut HashSet<Inode>,
        atime: &Atime,
    ) -> io::Result<()> {
        let dir = Dir::open_ambient_dir(&self.parent, ambient_authority())?;
        if inode(&dir.dir_metadata()?) != self.parent_inode {
            return Err(changed());
        }
        let actual = Stamp::new(&dir.symlink_metadata(&self.leaf)?);
        // Unlinking a hardlink updates its surviving aliases' ctime.
        if !self.original.matches(
            actual,
            directory,
            removed_links.contains(&self.original.inode)
                || atime.own_ctime_change(self.original.inode, self.original.ctime, actual.ctime),
        ) {
            return Err(changed());
        }
        if directory {
            dir.remove_dir(&self.leaf)
        } else {
            dir.remove_file(&self.leaf)?;
            removed_links.insert(actual.inode);
            Ok(())
        }
    }
}

struct Candidate {
    name: PathBuf,
    depth: usize,
    directory: bool,
    target: io::Result<Target>,
    archived: bool,
}

#[derive(Default)]
pub(super) struct Plan(Vec<Candidate>);

impl Plan {
    pub fn new(sources: &[Source]) -> Self {
        let mut plan = Self(Vec::with_capacity(sources.len()));
        for source in sources {
            plan.push(source);
        }
        plan
    }

    pub fn push(&mut self, source: &Source) {
        self.0.push(Candidate {
            name: source.entry.path.clone(),
            depth: source.disk.components().count(),
            directory: matches!(source.entry.kind, Kind::Directory),
            target: Target::new(source),
            archived: false,
        });
    }

    pub fn complete(&mut self, index: usize) {
        self.0[index].archived = true;
    }

    pub fn remove(self, atime: &Atime) -> Result<bool> {
        let mut failed = false;
        let mut directories = Vec::new();
        let mut removed_links = HashSet::new();
        let mut try_remove = |candidate: Candidate, directory: bool| -> Result<()> {
            xc_core::check_interrupt()?;
            let result = candidate
                .target
                .and_then(|target| target.remove(directory, &mut removed_links, atime));
            if let Err(error) = result {
                if error.kind() != io::ErrorKind::NotFound {
                    failed = true;
                    let reason = error.to_string();
                    let suffix = error.raw_os_error().map(|n| format!(" (os error {n})"));
                    let reason = suffix
                        .as_deref()
                        .and_then(|suffix| reason.strip_suffix(suffix))
                        .unwrap_or(&reason);
                    let action = if directory { "rmdir" } else { "unlink" };
                    let name = candidate.name.as_os_str().as_bytes();
                    let name = name
                        .strip_suffix(b"/")
                        .filter(|n| !n.is_empty())
                        .unwrap_or(name);
                    eprintln!(
                        "xct: {}: Cannot {action}: {reason}",
                        Path::new(OsStr::from_bytes(name)).display()
                    );
                }
            }
            Ok(())
        };
        for candidate in self.0.into_iter().filter(|candidate| candidate.archived) {
            if candidate.directory {
                directories.push(candidate);
            } else {
                try_remove(candidate, false)?;
            }
        }
        // Use actual disk paths, not the possibly transformed member names.
        directories.sort_by_key(|c| std::cmp::Reverse(c.depth));
        for candidate in directories {
            try_remove(candidate, true)?;
        }
        Ok(failed)
    }
}
