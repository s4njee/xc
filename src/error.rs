use crate::argv::NormalizeError;
use std::io;
use std::path::Path;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Argv(#[from] NormalizeError),
    #[error("{0}")]
    Usage(String),
    #[error(transparent)]
    Clap(clap::Error),
    #[error("{path}: {source}")]
    IoPath {
        path: String,
        #[source]
        source: io::Error,
    },
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("{0} is not implemented yet")]
    #[allow(dead_code)]
    Unimplemented(String),
    #[error("{0}")]
    Corrupt(String),
    #[error("{0}")]
    Incomplete(String),
    #[error("conflict at '{path}': {reason}")]
    Conflict { path: String, reason: String },
    #[error("refusing to extract '{path}': {reason}")]
    UnsafePath { path: String, reason: String },
    #[error("interrupted")]
    #[allow(dead_code)]
    Interrupted,
}

impl Error {
    pub fn usage(msg: impl Into<String>) -> Self {
        Self::Usage(msg.into())
    }

    pub fn io_path(path: impl AsRef<Path>, err: io::Error) -> Self {
        Self::IoPath {
            path: path.as_ref().display().to_string(),
            source: err,
        }
    }

    pub fn corrupt(msg: impl Into<String>) -> Self {
        Self::Corrupt(msg.into())
    }

    pub fn conflict(path: impl AsRef<Path>, reason: impl Into<String>) -> Self {
        Self::Conflict {
            path: path.as_ref().display().to_string(),
            reason: reason.into(),
        }
    }

    pub fn unsafe_path(path: impl AsRef<Path>, reason: impl Into<String>) -> Self {
        Self::UnsafePath {
            path: path.as_ref().display().to_string(),
            reason: reason.into(),
        }
    }

    pub fn exit_code(&self) -> i32 {
        match self {
            Error::Argv(_) | Error::Usage(_) | Error::Clap(_) | Error::Unimplemented(_) => 1,
            Error::Conflict { .. } => 2,
            Error::IoPath { .. } | Error::Io(_) => 3,
            Error::Corrupt(_) | Error::UnsafePath { .. } => 4,
            Error::Incomplete(_) => 5,
            Error::Interrupted => 130,
        }
    }
}
