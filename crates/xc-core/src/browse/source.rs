//! Where an index reads its archive from: positioned reads, so that any
//! number of readers can share one open file without a shared offset.

use crate::Error;
use crate::error::Result;
use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::sync::Arc;

/// Bytes an index can read at any offset, from any thread.
pub(crate) trait Source: Send + Sync + fmt::Debug {
    /// Read into `buf` at `offset`; zero at the end.
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize>;

    /// How many bytes there are.
    fn len(&self) -> u64;

    /// Fail when what is underneath changed since the index read it.
    fn check(&self) -> Result<()> {
        Ok(())
    }
}

/// Read as much of `buf` as there is at `offset`.
pub(crate) fn read_at_most(source: &dyn Source, buf: &mut [u8], offset: u64) -> io::Result<usize> {
    let mut done = 0;
    while done < buf.len() {
        match source.read_at(&mut buf[done..], offset + done as u64) {
            Ok(0) => break,
            Ok(n) => done += n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(done)
}

/// The file an index describes, to notice when it changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Identity {
    pub len: u64,
    pub modified: (i64, i64),
    pub device: u64,
    pub inode: u64,
}

impl Identity {
    pub fn of(file: &File) -> io::Result<Self> {
        let metadata = file.metadata()?;
        Ok(Self {
            len: metadata.len(),
            modified: (metadata.mtime(), metadata.mtime_nsec()),
            device: metadata.dev(),
            inode: metadata.ino(),
        })
    }
}

/// An open archive file, as it was when indexed.
#[derive(Debug)]
pub(crate) struct FileSource {
    pub file: File,
    pub identity: Identity,
}

impl Source for FileSource {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        self.file.read_at(buf, offset)
    }

    fn len(&self) -> u64 {
        self.identity.len
    }

    fn check(&self) -> Result<()> {
        if Identity::of(&self.file)? != self.identity {
            return Err(Error::source_changed(
                "the archive changed after it was opened; open it again",
            ));
        }
        Ok(())
    }
}

/// A part of another source, such as a member stored inside an archive.
#[derive(Debug)]
#[allow(dead_code)] // for nested archives (BRW-8)
pub(crate) struct Window {
    pub inner: Arc<dyn Source>,
    pub start: u64,
    pub len: u64,
}

impl Source for Window {
    fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
        if offset >= self.len {
            return Ok(0);
        }
        let room = ((self.len - offset) as usize).min(buf.len());
        self.inner.read_at(&mut buf[..room], self.start + offset)
    }

    fn len(&self) -> u64 {
        self.len
    }

    fn check(&self) -> Result<()> {
        self.inner.check()
    }
}

/// A reader and seeker over `start..end` of a source. Positions count
/// from `start`.
#[derive(Debug, Clone)]
pub(crate) struct Cursor {
    source: Arc<dyn Source>,
    start: u64,
    end: u64,
    position: u64,
}

impl Cursor {
    pub fn new(source: Arc<dyn Source>, start: u64, len: u64) -> Self {
        let end = start.saturating_add(len).min(source.len());
        Self {
            source,
            start,
            end,
            position: 0,
        }
    }

    pub fn whole(source: Arc<dyn Source>) -> Self {
        let len = source.len();
        Self::new(source, 0, len)
    }

    pub fn len(&self) -> u64 {
        self.end - self.start
    }
}

impl Read for Cursor {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let at = self.start + self.position;
        if at >= self.end || buf.is_empty() {
            return Ok(0);
        }
        let room = ((self.end - at) as usize).min(buf.len());
        let n = self.source.read_at(&mut buf[..room], at)?;
        self.position += n as u64;
        Ok(n)
    }
}

impl Seek for Cursor {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let target = match to {
            SeekFrom::Start(offset) => Some(offset),
            SeekFrom::Current(delta) => self.position.checked_add_signed(delta),
            SeekFrom::End(delta) => self.len().checked_add_signed(delta),
        };
        let target = target
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seek before the start"))?;
        self.position = target;
        Ok(target)
    }
}

#[cfg(test)]
pub(crate) mod recording {
    //! A source that records every read, for tests of what a read touches.
    use super::*;
    use std::sync::Mutex;

    #[derive(Debug, Default)]
    pub struct Recording {
        pub bytes: Vec<u8>,
        pub reads: Mutex<Vec<(u64, usize)>>,
    }

    impl Recording {
        pub fn new(bytes: Vec<u8>) -> Arc<Self> {
            Arc::new(Self {
                bytes,
                reads: Mutex::new(Vec::new()),
            })
        }

        pub fn take(&self) -> Vec<(u64, usize)> {
            std::mem::take(&mut *self.reads.lock().unwrap())
        }
    }

    impl Source for Recording {
        fn read_at(&self, buf: &mut [u8], offset: u64) -> io::Result<usize> {
            let start = (offset as usize).min(self.bytes.len());
            let n = buf.len().min(self.bytes.len() - start);
            buf[..n].copy_from_slice(&self.bytes[start..start + n]);
            if n > 0 {
                self.reads.lock().unwrap().push((offset, n));
            }
            Ok(n)
        }

        fn len(&self) -> u64 {
            self.bytes.len() as u64
        }
    }
}
