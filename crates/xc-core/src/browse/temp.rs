//! Temporary copies of members, for "open with" (backlog BRW-4).
//!
//! A [`TempArea`] is a directory, such as `$XDG_RUNTIME_DIR/xc`. Each
//! process that uses it makes one session directory inside it and holds an
//! advisory lock on a file in it for as long as the session lasts. A
//! process that crashes loses its lock with it, so the next session to
//! start removes every session directory nobody holds.

use crate::error::{Context, Result};
use std::fs::{self, File};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

const SESSION_PREFIX: &str = "session-";
const LOCK: &str = "lock";

/// Where temporary copies of members go. An [`Engine`](crate::job::Engine)
/// has one ([`Engine::temp_area`](crate::job::Engine::temp_area)); give it
/// to [`ArchiveIndex::extract_to_temp`](super::ArchiveIndex::extract_to_temp).
///
/// Nothing is created until the first copy is made. The session's
/// directory is removed when the area and every [`TempMember`] from it are
/// dropped.
#[derive(Debug)]
pub struct TempArea {
    root: PathBuf,
    session: Mutex<Option<Arc<Session>>>,
}

impl TempArea {
    /// An area in `root`, which is created when first used.
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            session: Mutex::new(None),
        }
    }

    /// The usual place: `$XDG_RUNTIME_DIR/xc`, or `xc-<uid>` in the
    /// system's temporary directory.
    pub fn default_location() -> PathBuf {
        match std::env::var_os("XDG_RUNTIME_DIR").filter(|dir| Path::new(dir).is_absolute()) {
            Some(runtime) => Path::new(&runtime).join("xc"),
            // SAFETY: getuid cannot fail and touches no memory.
            None => std::env::temp_dir().join(format!("xc-{}", unsafe { libc::getuid() })),
        }
    }

    /// The area's directory.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// This process's session, started on first use.
    pub(crate) fn session(&self) -> Result<Arc<Session>> {
        let mut session = self
            .session
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        if let Some(session) = &*session {
            return Ok(session.clone());
        }
        let started = Arc::new(Session::start(&self.root)?);
        *session = Some(started.clone());
        Ok(started)
    }
}

impl Default for TempArea {
    fn default() -> Self {
        Self::new(Self::default_location())
    }
}

/// One process's directory in a [`TempArea`], locked while it lives.
#[derive(Debug)]
pub(crate) struct Session {
    dir: PathBuf,
    /// Holds the lock; closing it releases the lock.
    _lock: File,
    next: AtomicU64,
}

/// Take `file`'s exclusive lock without waiting. False when another open
/// file holds it.
fn try_lock(file: &File) -> bool {
    // SAFETY: flock only reads the descriptor, which `file` keeps open.
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
}

impl Session {
    fn start(root: &Path) -> Result<Self> {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(root)
            .with_context(|| format!("creating {}", root.display()))?;
        sweep(root);
        let dir = tempfile::Builder::new()
            .prefix(SESSION_PREFIX)
            .tempdir_in(root)
            .with_context(|| format!("creating a session in {}", root.display()))?
            .keep();
        let lock = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(dir.join(LOCK))?;
        if !try_lock(&lock) {
            let _ = fs::remove_dir_all(&dir);
            return Err(crate::Error::invalid_request(
                "could not lock a new temporary session",
            ));
        }
        Ok(Self {
            dir,
            _lock: lock,
            next: AtomicU64::new(0),
        })
    }

    /// A new, empty directory for one member's copy.
    pub fn slot(self: &Arc<Self>) -> Result<PathBuf> {
        let n = self.next.fetch_add(1, Ordering::Relaxed);
        let dir = self.dir.join(n.to_string());
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&dir)
            .with_context(|| format!("creating {}", dir.display()))?;
        Ok(dir)
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// Remove the session directories in `root` that no live process holds:
/// those of processes that crashed or were killed.
fn sweep(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with(SESSION_PREFIX) {
            continue;
        }
        let dir = entry.path();
        match File::options().read(true).write(true).open(dir.join(LOCK)) {
            Ok(lock) if try_lock(&lock) => {
                let _ = fs::remove_dir_all(&dir);
            }
            Ok(_) => {} // In use.
            // No lock file: a session that crashed while starting, or not
            // ours. Remove it only once it is old enough not to be starting.
            Err(_) => {
                let stale = entry
                    .metadata()
                    .and_then(|metadata| metadata.modified())
                    .ok()
                    .and_then(|modified| modified.elapsed().ok())
                    .is_some_and(|age| age.as_secs() > 60);
                if stale {
                    let _ = fs::remove_dir_all(&dir);
                }
            }
        }
    }
}

/// A member copied out of an archive into a [`TempArea`]. Its file, and
/// the directory made for it, are removed when this is dropped.
#[derive(Debug)]
pub struct TempMember {
    path: PathBuf,
    dir: PathBuf,
    /// Keeps the session, and so its directory, alive.
    _session: Arc<Session>,
}

impl TempMember {
    pub(crate) fn new(path: PathBuf, dir: PathBuf, session: Arc<Session>) -> Self {
        Self {
            path,
            dir,
            _session: session,
        }
    }

    /// The copy's path. Its file name is the member's own, so that a
    /// program chosen by extension opens it.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempMember {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// A file name for a copy of the member named `name`: its last component,
/// with characters no file name should have replaced.
pub(crate) fn file_name(name: &str) -> String {
    let last = name.rsplit('/').find(|part| !part.is_empty()).unwrap_or("");
    let clean: String = last
        .chars()
        .map(|c| if c.is_control() || c == '\\' { '_' } else { c })
        .collect();
    match clean.as_str() {
        "" | "." | ".." => "member".into(),
        _ => clean,
    }
}
