//! Link fidelity policy for archives (A11).
//!
//! tar can represent symbolic and hard links natively; ZIP stores symlinks but
//! not hard links; 7z stores neither. `--links {fail,skip,dereference}` is the
//! explicit policy for every link a container cannot represent, so there is no
//! implicit format-dependent surprise.

use crate::cli::LinksPolicy;
use crate::error::Error;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// Which link kinds a container can represent natively.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeLinks {
    pub symlinks: bool,
    pub hard_links: bool,
}

impl NativeLinks {
    /// tar stores both kinds natively, so its writers never need the policy
    /// decision (kept for documentation and tests).
    #[cfg_attr(not(test), allow(dead_code))]
    pub const TAR: Self = Self {
        symlinks: true,
        hard_links: true,
    };
    pub const ZIP: Self = Self {
        symlinks: true,
        hard_links: false,
    };
    pub const SEVEN_Z: Self = Self {
        symlinks: false,
        hard_links: false,
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkKind {
    Symlink,
    HardLink,
}

/// The writer action for a link entry once the container and policy are known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkAction {
    /// The container can store the link; archive it as a link.
    Native,
    /// Store the target content in place of the link.
    Dereference,
    /// Omit the member (reported as a skipped entry).
    Skip,
    /// Refuse with a descriptive message.
    Fail(String),
}

pub fn decide(policy: LinksPolicy, native: NativeLinks, kind: LinkKind) -> LinkAction {
    let representable = match kind {
        LinkKind::Symlink => native.symlinks,
        LinkKind::HardLink => native.hard_links,
    };
    if representable {
        return LinkAction::Native;
    }
    let what = match kind {
        LinkKind::Symlink => "symlink",
        LinkKind::HardLink => "hard link",
    };
    match policy {
        LinksPolicy::Fail => LinkAction::Fail(format!(
            "{what} cannot be stored by this format (pass --links skip, --links dereference, or --dereference)"
        )),
        LinksPolicy::Skip => LinkAction::Skip,
        LinksPolicy::Dereference => LinkAction::Dereference,
    }
}

/// Number of directory entries referencing the file behind `meta`.
pub fn link_count(meta: &fs::Metadata) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        meta.nlink()
    }
    #[cfg(not(unix))]
    {
        // Windows can hard-link, but `Metadata::number_of_links` is still
        // unstable (`windows_by_handle`) and reading it would need a second
        // open by handle per entry. Answering 1 means xc never folds a second
        // name into a link header there: both names are archived in full,
        // which is correct, just larger. See README COMPATIBILITY.
        let _ = meta;
        1
    }
}

/// Identity of the inode behind `meta`, used to detect hard links.
fn inode_key(meta: &fs::Metadata) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some((meta.dev(), meta.ino()))
    }
    #[cfg(not(unix))]
    {
        // `volume_serial_number`/`file_index` are unstable on Windows for the
        // same reason as `number_of_links`. `None` disables hard-link folding
        // rather than guessing an identity, so no two files are ever wrongly
        // declared the same inode.
        let _ = meta;
        None
    }
}

/// Remembers archive names per inode so subsequent hard links can be
/// classified. Only meaningful when `dereference` is off (dereferencing
/// archives every path as an independent file).
pub struct HardLinkTracker {
    seen: HashMap<(u64, u64), PathBuf>,
}

impl HardLinkTracker {
    pub fn new() -> Self {
        Self {
            seen: HashMap::new(),
        }
    }

    /// Record `name` for `meta`'s inode. Returns the archive name of the first
    /// occurrence when the same inode was already archived — i.e. `name` is a
    /// hard link to that member.
    pub fn remember(&mut self, meta: &fs::Metadata, name: &Path) -> Option<PathBuf> {
        let key = inode_key(meta)?;
        if let Some(first) = self.seen.get(&key) {
            return Some(first.clone());
        }
        self.seen.insert(key, name.to_path_buf());
        None
    }
}

impl Default for HardLinkTracker {
    fn default() -> Self {
        Self::new()
    }
}

/// Spool the content a symlink currently points to, verifying the target did
/// not change while it was read. This is the `--links dereference` write path
/// for containers that cannot store links.
pub fn spool_dereferenced(path: &Path) -> Result<File, Error> {
    let before = crate::source::SourceSnapshot::capture_followed(path)?;
    let mut input = File::open(path).map_err(|e| Error::io_path(path, e))?;
    let mut spool = tempfile::tempfile().map_err(Error::Io)?;
    io::copy(&mut input, &mut spool).map_err(|e| Error::io_path(path, e))?;
    let after = crate::source::SourceSnapshot::capture_followed(path)?;
    if before != after {
        return Err(Error::io_path(
            path,
            io::Error::other("source changed while it was being archived"),
        ));
    }
    spool.seek(SeekFrom::Start(0)).map_err(Error::Io)?;
    Ok(spool)
}

/// Whether `path` is a Windows reparse point (symlink, junction, or mount
/// point). Used to classify Windows junction/reparse entries on extract.
#[cfg(windows)]
pub fn is_reparse_point(path: &Path) -> bool {
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    use std::os::windows::fs::MetadataExt;
    fs::symlink_metadata(path)
        .map(|meta| meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0)
        .unwrap_or(false)
}

/// Create a symlink at `out` pointing to `target`. On Windows this is a
/// best-effort classification of file vs directory targets (archive symlinks
/// carry a bare target string, so the two cannot always be told apart).
#[cfg(unix)]
pub fn create_link(target: &Path, out: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, out)
}

#[cfg(target_os = "windows")]
pub fn create_link(target: &Path, out: &Path) -> io::Result<()> {
    match std::os::windows::fs::symlink_file(target, out) {
        Ok(()) => Ok(()),
        Err(file_err) => match std::os::windows::fs::symlink_dir(target, out) {
            Ok(()) => Ok(()),
            Err(dir_err) => {
                // Report the more relevant of the two failures.
                let _ = (file_err, dir_err);
                Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    format!(
                        "creating a symlink requires Developer Mode or an elevated \
                         prompt on Windows (target: {})",
                        target.display()
                    ),
                ))
            }
        },
    }
}

#[cfg(all(not(unix), not(windows)))]
pub fn create_link(_target: &Path, _out: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "symlinks are not supported on this platform",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    // Both are used only by the symlink tests below, which are unix-only.
    #[cfg(unix)]
    use std::io::Read;
    #[cfg(unix)]
    use tempfile::tempdir;

    #[test]
    fn policy_decision_per_container() {
        // tar stores both kinds natively, regardless of the policy.
        for policy in [
            LinksPolicy::Fail,
            LinksPolicy::Skip,
            LinksPolicy::Dereference,
        ] {
            assert_eq!(
                decide(policy, NativeLinks::TAR, LinkKind::Symlink),
                LinkAction::Native
            );
            assert_eq!(
                decide(policy, NativeLinks::TAR, LinkKind::HardLink),
                LinkAction::Native
            );
        }
        // ZIP symlinks are native; ZIP hard links are not.
        assert_eq!(
            decide(LinksPolicy::Fail, NativeLinks::ZIP, LinkKind::Symlink),
            LinkAction::Native
        );
        assert!(matches!(
            decide(LinksPolicy::Fail, NativeLinks::ZIP, LinkKind::HardLink),
            LinkAction::Fail(_)
        ));
        assert_eq!(
            decide(LinksPolicy::Skip, NativeLinks::ZIP, LinkKind::HardLink),
            LinkAction::Skip
        );
        assert_eq!(
            decide(
                LinksPolicy::Dereference,
                NativeLinks::ZIP,
                LinkKind::HardLink
            ),
            LinkAction::Dereference
        );
        // 7z stores neither kind.
        assert!(matches!(
            decide(LinksPolicy::Fail, NativeLinks::SEVEN_Z, LinkKind::Symlink),
            LinkAction::Fail(_)
        ));
        assert_eq!(
            decide(LinksPolicy::Skip, NativeLinks::SEVEN_Z, LinkKind::Symlink),
            LinkAction::Skip
        );
    }

    #[cfg(unix)]
    #[test]
    fn hard_link_tracker_classifies_second_occurrence() {
        let dir = tempdir().unwrap();
        let a = dir.path().join("a");
        let b = dir.path().join("b");
        fs::write(&a, b"data").unwrap();
        fs::hard_link(&a, &b).unwrap();
        let meta_a = fs::symlink_metadata(&a).unwrap();
        let meta_b = fs::symlink_metadata(&b).unwrap();

        let mut tracker = HardLinkTracker::new();
        assert_eq!(tracker.remember(&meta_a, Path::new("a")), None);
        assert_eq!(
            tracker.remember(&meta_b, Path::new("b")).as_deref(),
            Some(Path::new("a"))
        );
    }

    #[cfg(unix)]
    #[test]
    fn spool_dereferenced_reads_target() {
        let dir = tempdir().unwrap();
        let target = dir.path().join("real.txt");
        let link = dir.path().join("alias.txt");
        fs::write(&target, b"hello dereference").unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let mut spool = spool_dereferenced(&link).unwrap();
        let mut contents = Vec::new();
        spool.read_to_end(&mut contents).unwrap();
        assert_eq!(&contents, b"hello dereference");
    }

    #[cfg(unix)]
    #[test]
    fn spool_dereferenced_fails_on_broken_link() {
        let dir = tempdir().unwrap();
        let link = dir.path().join("broken");
        std::os::unix::fs::symlink(dir.path().join("missing"), &link).unwrap();
        assert!(spool_dereferenced(&link).is_err());
    }
}
