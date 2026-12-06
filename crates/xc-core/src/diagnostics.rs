//! Warnings the engine reports without failing the operation.
//!
//! The engine never prints. A frontend installs a handler with
//! [`set_handler`] and formats each [`Warning`] its own way; without a
//! handler, warnings are dropped.
//!
//! The handler is process-wide. Per-job diagnostics replace it in backlog
//! stories API-2 and API-5.

use std::path::PathBuf;
use std::sync::OnceLock;

/// A condition worth reporting that does not stop the operation.
#[derive(Debug)]
#[non_exhaustive]
pub enum Warning {
    /// A walk found the archive being written among its inputs and left it out.
    ArchiveContainsItself { path: PathBuf },
    /// A walk did not descend into a directory on another filesystem.
    OtherFilesystem { path: PathBuf },
    /// Reading a file's SELinux context failed. `call` names the operation
    /// as GNU tar reports it, such as `lgetfileconat`.
    SelinuxRead {
        path: PathBuf,
        call: &'static str,
        reason: String,
    },
    /// Restoring a file's SELinux context failed. `call` names the operation
    /// as GNU tar reports it, such as `setfileconat`.
    SelinuxWrite {
        path: PathBuf,
        call: &'static str,
        reason: String,
    },
}

type Handler = Box<dyn Fn(&Warning) + Send + Sync>;

static HANDLER: OnceLock<Handler> = OnceLock::new();

/// Install the process-wide warning handler. Only the first call has an
/// effect; it returns `false` if a handler was already installed.
pub fn set_handler(handler: impl Fn(&Warning) + Send + Sync + 'static) -> bool {
    HANDLER.set(Box::new(handler)).is_ok()
}

/// Report `warning` to the installed handler, if any.
pub fn warn(warning: Warning) {
    if let Some(handler) = HANDLER.get() {
        handler(&warning);
    }
}
