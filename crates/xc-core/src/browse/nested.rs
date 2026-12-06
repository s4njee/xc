//! Archives inside archives (backlog BRW-8).
//!
//! A member stored as it is is read in place, through a [`Window`] onto
//! the outer archive. Any other member is first copied, decoded, to a
//! temporary file in a [`TempArea`]: a spool. The spool belongs to the
//! inner index and is removed when it is dropped, or at once if copying
//! fails or is cancelled. Limits on depth and on the bytes spooled at once
//! are set where the outermost archive is opened, and shared by every
//! archive inside it.

use super::source::{FileSource, Identity, Source, Window};
use super::store::flag;
use super::{ArchiveIndex, EntryId, OpenOptions, TempArea, TempMember, read};
use crate::error::{Context, Result};
use crate::{Error, ErrorKind};
use std::fs::File;
use std::io::{self, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// The limits of one nesting chain, and what it spools now.
#[derive(Debug)]
pub(crate) struct Budget {
    max_depth: u32,
    max_spool: u64,
    spooled: AtomicU64,
}

impl Budget {
    fn exceeded(limit: &str, message: String) -> Error {
        Error::new(
            ErrorKind::LimitExceeded {
                limit: limit.into(),
            },
            message,
        )
    }

    /// Take `bytes` of spool space, or fail without taking any.
    fn reserve(&self, bytes: u64) -> io::Result<()> {
        let mut used = self.spooled.load(Ordering::Relaxed);
        loop {
            let wanted = used.saturating_add(bytes);
            if wanted > self.max_spool {
                return Err(io::Error::other(Self::exceeded(
                    "temporary space",
                    format!(
                        "archives opened inside others may spool at most {} bytes at once",
                        self.max_spool
                    ),
                )));
            }
            match self.spooled.compare_exchange_weak(
                used,
                wanted,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return Ok(()),
                Err(now) => used = now,
            }
        }
    }

    fn release(&self, bytes: u64) {
        self.spooled.fetch_sub(bytes, Ordering::Relaxed);
    }
}

/// Where an index sits in a chain of nested archives.
#[derive(Clone, Debug)]
pub(crate) struct Nesting {
    depth: u32,
    budget: Arc<Budget>,
}

impl Nesting {
    /// The outermost archive, with the limits in `options`.
    pub fn outermost(options: &OpenOptions) -> Self {
        Self {
            depth: 0,
            budget: Arc::new(Budget {
                max_depth: options.max_depth,
                max_spool: options.max_spool,
                spooled: AtomicU64::new(0),
            }),
        }
    }
}

/// A spooled member, held by the index that reads it.
#[derive(Debug)]
pub(crate) struct Spool {
    _copy: TempMember,
    bytes: u64,
    budget: Arc<Budget>,
}

impl Drop for Spool {
    fn drop(&mut self) {
        // The copy's own drop removes the file.
        self.budget.release(self.bytes);
    }
}

/// A writer that takes spool space from a budget for every byte, and
/// gives it back unless kept.
pub(crate) struct Counted<'a, W> {
    inner: W,
    budget: Option<&'a Budget>,
    written: u64,
    kept: bool,
}

impl<'a, W> Counted<'a, W> {
    pub fn new(inner: W, budget: Option<&'a Budget>) -> Self {
        Self {
            inner,
            budget,
            written: 0,
            kept: false,
        }
    }

    /// Keep the space taken: the spool now owns it.
    pub fn keep(&mut self) {
        self.kept = true;
    }
}

impl<W: Write> Write for Counted<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Some(budget) = self.budget {
            budget.reserve(buf.len() as u64)?;
        }
        match self.inner.write(buf) {
            Ok(n) => {
                if let Some(budget) = self.budget {
                    budget.release((buf.len() - n) as u64);
                }
                self.written += n as u64;
                Ok(n)
            }
            Err(error) => {
                if let Some(budget) = self.budget {
                    budget.release(buf.len() as u64);
                }
                Err(error)
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl<W> Drop for Counted<'_, W> {
    fn drop(&mut self) {
        if let (Some(budget), false) = (self.budget, self.kept) {
            budget.release(self.written);
        }
    }
}

impl ArchiveIndex {
    /// Open entry `id`, itself an archive, as an index of its own: a
    /// `.tar.gz` inside a ZIP, say.
    ///
    /// A member the outer archive stores as it is ([`super::Access::Direct`])
    /// is read in place. Any other member is decoded into a temporary file
    /// in `area` first, which belongs to the returned index and is removed
    /// when it is dropped, and at once if this fails or is cancelled
    /// ([`crate::cancel`]). `options` gives progress for reading the inner
    /// archive; its cache is not used, and the limits on depth and on
    /// temporary space are those the outermost archive was opened with
    /// ([`OpenOptions::nesting`]). Exceeding them fails with
    /// `LimitExceeded`.
    pub fn open_member(
        &self,
        id: EntryId,
        area: &TempArea,
        options: &OpenOptions,
    ) -> Result<ArchiveIndex> {
        let budget = &self.nesting.budget;
        let depth = self.nesting.depth + 1;
        if depth > budget.max_depth {
            return Err(Budget::exceeded(
                "nesting depth",
                format!(
                    "archives may be opened at most {} levels inside others",
                    budget.max_depth
                ),
            )
            .in_archive(&self.path));
        }
        let (target, record) = self.contents_of(id)?;
        let name = self.text(self.store.name(record), Some(record));
        // A display path: outer archive, then member. An absolute member
        // name must not replace it.
        let path = self.path.join(name.trim_start_matches('/'));
        let (source, spool): (Arc<dyn Source>, Option<Spool>) = if record.has(flag::DIRECT) {
            self.source.check()?;
            let start = read::direct_start(&self.source, self.format, record)
                .map_err(|error| error.in_archive(&self.path))?;
            let window = Window {
                inner: self.source.clone(),
                start,
                len: record.size,
            };
            (Arc::new(window), None)
        } else {
            let (copy, bytes) = self.copy_to_temp(target, area, Some(budget))?;
            let spool = Spool {
                _copy: copy,
                bytes,
                budget: budget.clone(),
            };
            let file = File::open(spool._copy.path())
                .with_context(|| format!("opening {}", spool._copy.path().display()))?;
            let identity = Identity::of(&file)?;
            (Arc::new(FileSource { file, identity }), Some(spool))
        };
        let mut index = ArchiveIndex::scan(path, source, &options.progress)?;
        index.nesting = Nesting {
            depth,
            budget: budget.clone(),
        };
        index._spool = spool;
        Ok(index)
    }

    /// How many archives this one is inside: zero for one opened from a
    /// file.
    pub fn depth(&self) -> u32 {
        self.nesting.depth
    }
}
