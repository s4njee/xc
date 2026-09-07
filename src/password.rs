use crate::error::Error;
use std::fs::File;
use std::io::{self, IsTerminal, Read};
use std::path::Path;
use std::sync::Arc;

/// Password input is deliberately represented by its source, never by the
/// secret itself, until an archive operation actually needs it.
#[derive(Debug, Clone)]
pub enum Source {
    File(std::path::PathBuf),
    Environment(String),
    FileDescriptor(u32),
    Prompt,
    /// The secret is already in this process's memory and was never written to
    /// a file, an environment variable, or a pipe.
    ///
    /// This is the variant an embedder uses: a GUI has the password in a text
    /// field, and routing it through `--password-file` would mean putting it on
    /// disk. `Arc` rather than a plain `Secret` so a job can be cloned (the
    /// planner clones `Job` freely) without copying the bytes, and so the one
    /// buffer is wiped exactly once when the last holder drops it.
    Memory(Arc<Secret>),
}

/// Best-effort secret lifetime protection for password material read by xc.
/// The archive libraries may make their own internal copies as required by
/// their APIs, but this buffer is wiped when it leaves scope.
pub struct Secret(Vec<u8>);

impl Secret {
    /// Take ownership of secret bytes already held in memory.
    ///
    /// No trimming: a trailing newline in a *file* is the editor's, but a
    /// trailing space typed into a password box is the user's, and guessing
    /// which they meant is how a correct password starts failing.
    pub fn from_bytes(bytes: Vec<u8>) -> Result<Self, Error> {
        if std::str::from_utf8(&bytes).is_err() {
            return Err(Error::usage("password input must be valid UTF-8"));
        }
        Ok(Self(bytes))
    }

    /// Convenience over [`Secret::from_bytes`] for a `String` the caller
    /// already holds. The `String`'s own buffer is moved, not copied, so no
    /// second unwiped copy is created here -- though whatever produced the
    /// `String` may of course have left one.
    pub fn from_string(value: String) -> Self {
        Self(value.into_bytes())
    }

    /// A second, independently-zeroising copy of the same secret.
    ///
    /// Not `Clone`: copying a password is a deliberate act, and the name is
    /// meant to be visible at the call site. [`read`] uses it to hand a
    /// `Secret` back for a [`Source::Memory`] it only borrows.
    pub fn duplicate(&self) -> Self {
        Self(self.0.clone())
    }

    pub fn as_str(&self) -> &str {
        // Constructors validate UTF-8 before creating Secret.
        std::str::from_utf8(&self.0).expect("password source is UTF-8")
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

/// Never the bytes. `Source` derives `Debug`, and `Source::Memory` holds one
/// of these, so the derived formatter would otherwise print the password into
/// any diagnostic that formats a job.
impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        // Volatile, because this buffer is never read again: a plain loop --
        // or the `fill(0)` clippy suggests in its place -- is a dead store the
        // optimizer is free to delete outright, leaving the password in the
        // freed allocation. Enabling `lto = "fat"` and `codegen-units = 1`
        // widens what the optimizer can see, so the profile change in S11 makes
        // that more likely, not less.
        for byte in &mut self.0 {
            // SAFETY: `byte` is a valid, aligned, uniquely borrowed `u8`.
            unsafe { std::ptr::write_volatile(byte, 0) };
        }
        // Keep the writes from being reordered past the deallocation.
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }
}

pub fn read(source: &Source) -> Result<Secret, Error> {
    let mut bytes = match source {
        Source::File(path) => read_file(path)?,
        Source::Environment(name) => std::env::var(name)
            .map(|value| value.into_bytes())
            .map_err(|_| {
                Error::usage(format!("password environment variable '{name}' is not set"))
            })?,
        Source::FileDescriptor(fd) => read_fd(*fd)?,
        // Already in memory and already validated by its constructor. Returned
        // as its own copy so the caller owns a `Secret` like every other arm;
        // both buffers wipe themselves.
        Source::Memory(secret) => return Ok(secret.duplicate()),
        Source::Prompt => {
            if !io::stdin().is_terminal() && !io::stderr().is_terminal() {
                return Err(Error::usage("--password-prompt requires a TTY"));
            }
            rpassword::prompt_password("Password: ")
                .map_err(|e| Error::io_path("password prompt", e))?
                .into_bytes()
        }
    };
    trim_line_ending(&mut bytes);
    if std::str::from_utf8(&bytes).is_err() {
        return Err(Error::usage("password input must be valid UTF-8"));
    }
    Ok(Secret(bytes))
}

fn read_file(path: &Path) -> Result<Vec<u8>, Error> {
    let mut file = File::open(path).map_err(|e| Error::io_path(path, e))?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|e| Error::io_path(path, e))?;
    Ok(bytes)
}

#[cfg(unix)]
fn read_fd(fd: u32) -> Result<Vec<u8>, Error> {
    use std::os::fd::{FromRawFd, RawFd};
    let fd = i32::try_from(fd).map_err(|_| Error::usage("--password-fd is out of range"))?;
    // Ownership is intentionally transferred: password fds are one-shot input
    // handles, and closing them prevents accidental reuse after the operation.
    let mut file = unsafe { File::from_raw_fd(fd as RawFd) };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|e| Error::io_path(format!("password fd {fd}"), e))?;
    Ok(bytes)
}

#[cfg(not(unix))]
fn read_fd(_fd: u32) -> Result<Vec<u8>, Error> {
    Err(Error::usage("--password-fd is only supported on Unix"))
}

fn trim_line_ending(bytes: &mut Vec<u8>) {
    if bytes.last() == Some(&b'\n') {
        bytes.pop();
        if bytes.last() == Some(&b'\r') {
            bytes.pop();
        }
    }
}
