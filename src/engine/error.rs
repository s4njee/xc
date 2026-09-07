//! Failures, classified.
//!
//! The command line reports failures as sentences and an exit code, which is
//! the right shape for a terminal and the wrong one for a program: a GUI has to
//! *decide* something — prompt for a password, ask the user to find a missing
//! volume part, offer to free space — and it cannot decide that from prose.
//!
//! [`EngineError`] is that decision surface. Every variant keeps the message xc
//! already wrote, so a host that has nothing better to do than show text still
//! shows xc's own words; the variant is what lets it do better than that.

use crate::error::Error;
use std::fmt;
use std::path::PathBuf;

/// Why an engine operation stopped.
///
/// The `message` on each variant is the user-facing line xc would have printed
/// on the command line, already sanitized for display (archive member names and
/// codec diagnostics are untrusted bytes; see [`crate::error::safe_message`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EngineError {
    /// The request itself is impossible or self-contradictory: a format that
    /// cannot be written, a password for a container that has no encryption, a
    /// destination that is also a source.
    Usage { message: String },
    /// A destination path already exists and the conflict policy said stop.
    Conflict { path: String, message: String },
    /// The filesystem refused. `path` names what was being touched when it did.
    Io { path: String, message: String },
    /// The archive's bytes are wrong. Re-fetching is the only fix.
    Corrupt { message: String },
    /// The archive's bytes are *missing*: it ends early. Often a copy still in
    /// flight, which is worth suggesting before "damaged" is.
    Truncated { message: String },
    /// A member named a path that would escape the destination.
    UnsafePath { path: String, message: String },
    /// The archive is encrypted and no password was supplied.
    PasswordRequired { message: String },
    /// A password was supplied and it is not the right one.
    WrongPassword { message: String },
    /// A numbered volume set is incomplete. `expected` is the exact file to go
    /// looking for, which is the whole point of the variant.
    MissingVolume { expected: PathBuf, message: String },
    /// The destination volume cannot hold the result. Raised by the engine's
    /// own preflight, before any bytes are written, so `needed` is an estimate
    /// and `free` is a measurement.
    InsufficientSpace { needed: u64, free: u64 },
    /// The job's [`crate::interrupt::CancelToken`] was tripped, or the process
    /// took a Ctrl-C. Temporaries have already been cleaned up.
    Cancelled,
}

impl EngineError {
    /// A short, stable identifier for the variant. Handy for IPC, logs, and
    /// tests that should not depend on wording.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Usage { .. } => "usage",
            Self::Conflict { .. } => "conflict",
            Self::Io { .. } => "io",
            Self::Corrupt { .. } => "corrupt",
            Self::Truncated { .. } => "truncated",
            Self::UnsafePath { .. } => "unsafe_path",
            Self::PasswordRequired { .. } => "password_required",
            Self::WrongPassword { .. } => "wrong_password",
            Self::MissingVolume { .. } => "missing_volume",
            Self::InsufficientSpace { .. } => "insufficient_space",
            Self::Cancelled => "cancelled",
        }
    }

    /// The user-facing text, in xc's own S9 wording where one exists.
    pub fn message(&self) -> String {
        match self {
            Self::Usage { message }
            | Self::Conflict { message, .. }
            | Self::Io { message, .. }
            | Self::Corrupt { message }
            | Self::Truncated { message }
            | Self::UnsafePath { message, .. }
            | Self::PasswordRequired { message }
            | Self::WrongPassword { message }
            | Self::MissingVolume { message, .. } => message.clone(),
            Self::InsufficientSpace { needed, free } => format!(
                "not enough free space: {} needed, {} available",
                crate::stats::fmt_bytes(*needed),
                crate::stats::fmt_bytes(*free)
            ),
            Self::Cancelled => "cancelled".to_string(),
        }
    }

    pub fn usage(message: impl Into<String>) -> Self {
        Self::Usage {
            message: message.into(),
        }
    }

    /// The exit code the command line would have used for the same failure, so
    /// a host that shells out and a host that links get comparable results.
    pub fn exit_code(&self) -> i32 {
        match self {
            Self::Usage { .. } => 1,
            Self::Conflict { .. } => 2,
            Self::Io { .. } | Self::InsufficientSpace { .. } => 3,
            Self::Corrupt { .. } | Self::UnsafePath { .. } => 4,
            Self::Truncated { .. } => 5,
            Self::PasswordRequired { .. } | Self::WrongPassword { .. } => 1,
            Self::MissingVolume { .. } => 4,
            Self::Cancelled => 130,
        }
    }
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

impl std::error::Error for EngineError {}

/// Wording that identifies an encrypted archive whose password is missing.
///
/// Matching on text is not the classification anyone would design; it is the
/// classification the archive libraries permit. `sevenz_rust2` and `zip` each
/// have a typed variant for this, but xc's readers have already turned them
/// into `Error::usage` sentences by the time an engine call sees them, and
/// those readers belong to another lane. The markers below are the exact
/// substrings `archive::sevenzip::sz_password` and `archive::zip::zip_error`
/// write, and `tests/engine.rs` fails if either stops producing them — which is
/// the property that actually matters, and is the one a typed error would give
/// for free if the readers were this lane's to change.
const PASSWORD_REQUIRED_MARKERS: &[&str] = &["password required"];

/// Wording that identifies a password that was supplied and rejected.
const WRONG_PASSWORD_MARKERS: &[&str] = &[
    "invalid archive password",
    "invalid zip password",
    "wrong password",
];

/// Wording `archive::volume` uses when a numbered set has a hole in it.
const MISSING_VOLUME_MARKERS: &[&str] = &[
    "missing volume part ",
    "missing selected volume part ",
    "missing volume parts for ",
];

/// The two phrases `archive::extract::describe_read_failure` puts on a read
/// failure once it has decided which kind it is. They are the S9 wording, and
/// the only place in xc that distinguishes "ends early" from "is damaged".
const TRUNCATED_MARKER: &str = "archive ends early";

impl From<Error> for EngineError {
    fn from(error: Error) -> Self {
        // Interrupted first and unconditionally: a cancelled job's message is
        // whatever it happened to be holding when it stopped, and none of the
        // classifiers below should get to reinterpret it.
        if matches!(error, Error::Interrupted) {
            return Self::Cancelled;
        }
        let message = error.to_string();
        let haystack = message.to_ascii_lowercase();

        if PASSWORD_REQUIRED_MARKERS
            .iter()
            .any(|marker| haystack.contains(marker))
        {
            return Self::PasswordRequired { message };
        }
        if WRONG_PASSWORD_MARKERS
            .iter()
            .any(|marker| haystack.contains(marker))
        {
            return Self::WrongPassword { message };
        }
        if let Some(expected) = missing_volume_path(&message) {
            return Self::MissingVolume { expected, message };
        }

        match error {
            Error::Interrupted => Self::Cancelled,
            Error::Conflict { path, .. } => Self::Conflict { path, message },
            Error::UnsafePath { path, .. } => Self::UnsafePath { path, message },
            Error::Argv(_) | Error::Usage(_) | Error::Clap(_) | Error::Unimplemented(_) => {
                Self::Usage { message }
            }
            Error::Incomplete(_) => Self::Truncated { message },
            Error::Corrupt(_) | Error::Decode(_) => {
                if haystack.contains(TRUNCATED_MARKER) {
                    Self::Truncated { message }
                } else {
                    Self::Corrupt { message }
                }
            }
            Error::IoPath { path, source } => {
                // A truncation caught mid-stream by a codec arrives as an I/O
                // failure rather than a decode one; `describe_read_failure` has
                // already labelled it by then, so the label is what decides.
                if haystack.contains(TRUNCATED_MARKER) {
                    Self::Truncated { message }
                } else if source.kind() == std::io::ErrorKind::StorageFull {
                    Self::InsufficientSpace { needed: 0, free: 0 }
                } else {
                    Self::Io { path, message }
                }
            }
            Error::Io(source) => {
                if haystack.contains(TRUNCATED_MARKER) {
                    Self::Truncated { message }
                } else if source.kind() == std::io::ErrorKind::StorageFull {
                    Self::InsufficientSpace { needed: 0, free: 0 }
                } else {
                    Self::Io {
                        path: String::new(),
                        message,
                    }
                }
            }
        }
    }
}

/// Pull the exact part file out of a missing-volume message.
///
/// `archive::volume` writes `missing volume part BASE.002 for PATH`; the part
/// name is what a host needs in order to say "find me this file", so it is
/// recovered rather than left inside the sentence. A message that does not fit
/// the shape still classifies as `MissingVolume` — with the archive path as the
/// expectation, which is never worse than not classifying it at all.
fn missing_volume_path(message: &str) -> Option<PathBuf> {
    let lower = message.to_ascii_lowercase();
    let marker = MISSING_VOLUME_MARKERS
        .iter()
        .find(|marker| lower.contains(*marker))?;
    let start = lower.find(*marker)? + marker.len();
    let rest = message[start..].trim();
    // `... for <archive>` closes the sentence; the part is everything before it.
    let part = match rest.find(" for ") {
        Some(index) => &rest[..index],
        None => rest,
    };
    let part = part.trim();
    Some(PathBuf::from(if part.is_empty() { rest } else { part }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupt_is_cancelled() {
        assert_eq!(
            EngineError::from(Error::Interrupted),
            EngineError::Cancelled
        );
    }

    #[test]
    fn password_required_is_classified_from_the_readers_own_wording() {
        let error = Error::usage(
            "a.7z: password required; use --password-file, --password-env, \
             --password-fd, or --password-prompt",
        );
        assert_eq!(EngineError::from(error).kind(), "password_required");
    }

    #[test]
    fn wrong_password_is_not_confused_with_a_missing_one() {
        let error = Error::usage("a.7z: invalid archive password");
        assert_eq!(EngineError::from(error).kind(), "wrong_password");
    }

    #[test]
    fn missing_volume_carries_the_file_to_look_for() {
        let error = Error::corrupt("missing volume part big.tar.zst.002 for big.tar.zst.001");
        match EngineError::from(error) {
            EngineError::MissingVolume { expected, .. } => {
                assert_eq!(expected, PathBuf::from("big.tar.zst.002"));
            }
            other => panic!("classified as {}", other.kind()),
        }
    }

    #[test]
    fn truncation_and_damage_are_different_answers() {
        let ends_early = Error::Decode("a.tar.zst: archive ends early — …".to_string());
        assert_eq!(EngineError::from(ends_early).kind(), "truncated");
        let damaged = Error::Decode("a.tar.zst: archive is damaged — …".to_string());
        assert_eq!(EngineError::from(damaged).kind(), "corrupt");
    }

    #[test]
    fn a_plain_io_failure_keeps_its_path() {
        let error = Error::io_path(
            "/tmp/x",
            std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied"),
        );
        match EngineError::from(error) {
            EngineError::Io { path, .. } => assert_eq!(path, "/tmp/x"),
            other => panic!("classified as {}", other.kind()),
        }
    }
}
