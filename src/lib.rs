//! `xc` as a library.
//!
//! The `xc` binary is a thin front end over this crate: `main.rs` parses argv,
//! builds a [`plan::Job`], and hands it to [`archive`]. Everything the CLI can
//! do is therefore reachable from Rust without going through a process.
//!
//! # Two surfaces
//!
//! * The **internal** modules below (`archive`, `plan`, `progress`, …) are the
//!   CLI's own machinery. They are `pub` so the binary — a separate crate —
//!   can reach them, and because integration tests and `xc bench` link against
//!   them. They are *not* a stability promise: names and shapes here follow
//!   whatever the command line needs.
//! * [`engine`] is the **GUI-facing API**. It is the surface the xebra desktop
//!   app links, and the one that carries structured progress, per-job
//!   cancellation, in-memory passwords, classified errors and a capability
//!   table. New embedders should use `engine` and nothing else.
//!
//! ```no_run
//! use std::path::PathBuf;
//! use std::sync::Arc;
//! use xc::engine::{self, CancelToken, CreateRequest, ProgressEvent, ProgressSink};
//!
//! struct Printer;
//! impl ProgressSink for Printer {
//!     fn on_progress(&self, event: &ProgressEvent) {
//!         println!("{:?} {} bytes", event.phase, event.bytes_done);
//!     }
//! }
//!
//! let request = CreateRequest::new(
//!     vec![PathBuf::from("/tmp/photos")],
//!     PathBuf::from("/tmp/photos.tar.zst"),
//! );
//! let report = engine::create(&request, Arc::new(Printer), CancelToken::new())?;
//! println!("wrote {} bytes", report.archive_bytes);
//! # Ok::<(), engine::EngineError>(())
//! ```

// `source::SourceSnapshot::len` became a public method the moment the modules
// below stopped being private to the binary, and clippy then asks for an
// `is_empty` beside it. That `len` is a file's byte length, not a container
// size, so `is_empty` would be a nonsense method -- and `source.rs` belongs to
// the Windows-port lane, so the fix is not this one's to make. Allowed at the
// crate root, which is where the visibility change that provoked it lives.
#![allow(clippy::len_without_is_empty)]

pub mod archive;
pub mod argv;
pub mod backup;
pub mod bench;
pub mod cli;
pub mod codec;
pub mod corpus;
pub mod engine;
pub mod environment;
pub mod error;
pub mod format;
pub mod interrupt;
pub mod junk;
pub mod links;
pub mod manifest;
pub mod mistake;
pub mod password;
pub mod plan;
pub mod profile;
pub mod progress;
pub mod prompt;
pub mod selection;
pub mod shell;
pub mod source;
pub mod sparse;
pub mod stats;
