//! The compact form of an archive index: one fixed-size [`Record`] per
//! entry, with names, link targets and owner names in shared arenas.
//!
//! An index of a million entries has to fit in a GUI's memory. A record is
//! 128 bytes; the strings it refers to are stored once each.

use crate::error::Result;
use crate::{Error, ErrorKind};
use std::collections::{BTreeMap, HashMap};

/// No value: an absent owner name or method.
pub(crate) const NONE: u32 = u32::MAX;
/// No compression method.
pub(crate) const NO_METHOD: u16 = u16::MAX;

/// Flags of a [`Record`].
pub(crate) mod flag {
    pub const PACKED: u32 = 1 << 0;
    pub const CRC: u32 = 1 << 1;
    pub const MODE: u32 = 1 << 2;
    pub const UID: u32 = 1 << 3;
    pub const GID: u32 = 1 << 4;
    pub const ENCRYPTED: u32 = 1 << 5;
    pub const SPARSE: u32 = 1 << 6;
    /// The archive marks the name as UTF-8.
    pub const UTF8: u32 = 1 << 7;
    pub const COMMENT: u32 = 1 << 8;
    pub const LINK: u32 = 1 << 9;
    /// The member's bytes are stored as-is and contiguously at `data`.
    pub const DIRECT: u32 = 1 << 10;
    /// The archive stores its uncompressed size.
    pub const SIZE: u32 = 1 << 11;
    /// Bits 16..20: which of `seconds` hold a time.
    pub const TIME: u32 = 1 << 16;
}

/// Which time a slot of [`Record::seconds`] holds.
#[derive(Clone, Copy)]
pub(crate) enum Time {
    Modified = 0,
    Accessed = 1,
    Changed = 2,
    Created = 3,
}

/// One entry. Every field is an integer, so any bytes are a valid record:
/// the index cache relies on it.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Record {
    /// The uncompressed size.
    pub size: u64,
    /// The bytes it takes in the archive, when the format says.
    pub packed: u64,
    /// Where its headers start: a tar member's first header, a ZIP local
    /// header. In the decoded stream for compressed tar.
    pub header: u64,
    /// Where its stored data starts, when known without reading headers.
    pub data: u64,
    /// Modified, accessed, changed and created, as Unix seconds.
    pub seconds: [i64; 4],
    pub nanos: [u32; 4],
    pub name: u32,
    pub name_len: u32,
    pub link: u32,
    pub link_len: u32,
    pub crc: u32,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    /// Owner names, as indexes into [`Store::owners`].
    pub user: u32,
    pub group: u32,
    pub flags: u32,
    /// The format's own number for the compression method.
    pub method: u16,
    pub kind: u8,
    pub reserved: u8,
}

// No padding: the cache writes records as bytes.
const _: () = assert!(std::mem::size_of::<Record>() == 128);

impl Record {
    pub fn has(&self, flag: u32) -> bool {
        self.flags & flag != 0
    }

    pub fn set_time(&mut self, which: Time, seconds: i64, nanos: u32) {
        self.seconds[which as usize] = seconds;
        self.nanos[which as usize] = nanos;
        self.flags |= flag::TIME << which as u32;
    }

    pub fn time(&self, which: Time) -> Option<(i64, u32)> {
        self.has(flag::TIME << which as u32)
            .then(|| (self.seconds[which as usize], self.nanos[which as usize]))
    }
}

/// The kind of an entry, as stored in [`Record::kind`].
pub(crate) mod kind {
    pub const FILE: u8 = 0;
    pub const DIRECTORY: u8 = 1;
    pub const SYMLINK: u8 = 2;
    pub const HARDLINK: u8 = 3;
    pub const OTHER: u8 = 4;
}

/// Records and the strings they refer to.
#[derive(Clone, Debug, Default)]
pub(crate) struct Store {
    pub records: Vec<Record>,
    /// Names and link targets, as the archive stores them.
    pub bytes: Vec<u8>,
    pub owners: Vec<Vec<u8>>,
    /// Per-entry comments, which few archives have.
    pub comments: BTreeMap<u32, Vec<u8>>,
}

/// Builds a [`Store`], interning owner names.
#[derive(Default)]
pub(crate) struct Builder {
    pub store: Store,
    owners: HashMap<Vec<u8>, u32>,
}

impl Store {
    fn span(&mut self, bytes: &[u8]) -> Result<(u32, u32)> {
        let too_big = || {
            Error::new(
                ErrorKind::LimitExceeded {
                    limit: "index names".into(),
                },
                "the archive's names take more than 4 GiB",
            )
        };
        let start = u32::try_from(self.bytes.len()).map_err(|_| too_big())?;
        let len = u32::try_from(bytes.len()).map_err(|_| too_big())?;
        start.checked_add(len).ok_or_else(too_big)?;
        self.bytes.extend_from_slice(bytes);
        Ok((start, len))
    }

    /// Give `record` the link target `target`.
    pub fn set_link(&mut self, record: &mut Record, target: &[u8]) -> Result<()> {
        (record.link, record.link_len) = self.span(target)?;
        record.flags |= flag::LINK;
        Ok(())
    }
}

impl Builder {
    /// A record for an entry named `name`, not yet added.
    pub fn record(&mut self, name: &[u8], kind: u8) -> Result<Record> {
        let (name, name_len) = self.store.span(name)?;
        Ok(Record {
            name,
            name_len,
            kind,
            user: NONE,
            group: NONE,
            method: NO_METHOD,
            ..Record::default()
        })
    }

    pub fn link(&mut self, record: &mut Record, target: &[u8]) -> Result<()> {
        self.store.set_link(record, target)
    }

    pub fn owner(&mut self, name: &[u8]) -> u32 {
        if name.is_empty() {
            return NONE;
        }
        if let Some(&id) = self.owners.get(name) {
            return id;
        }
        let id = self.store.owners.len() as u32;
        self.store.owners.push(name.to_vec());
        self.owners.insert(name.to_vec(), id);
        id
    }

    pub fn comment(&mut self, record: &mut Record, comment: &[u8]) {
        if !comment.is_empty() {
            record.flags |= flag::COMMENT;
            self.store
                .comments
                .insert(self.store.records.len() as u32, comment.to_vec());
        }
    }

    pub fn push(&mut self, record: Record) -> Result<()> {
        if self.store.records.len() >= NONE as usize {
            return Err(Error::new(
                ErrorKind::LimitExceeded {
                    limit: "index entries".into(),
                },
                "the archive has more than 4,294,967,294 entries",
            ));
        }
        self.store.records.push(record);
        Ok(())
    }

    pub fn finish(mut self) -> Store {
        self.store.records.shrink_to_fit();
        self.store.bytes.shrink_to_fit();
        self.store
    }
}

impl Store {
    pub fn name(&self, record: &Record) -> &[u8] {
        let start = record.name as usize;
        &self.bytes[start..start + record.name_len as usize]
    }

    pub fn link(&self, record: &Record) -> Option<&[u8]> {
        record.has(flag::LINK).then(|| {
            let start = record.link as usize;
            &self.bytes[start..start + record.link_len as usize]
        })
    }

    pub fn owner(&self, id: u32) -> Option<&[u8]> {
        self.owners.get(id as usize).map(Vec::as_slice)
    }

    /// Heap bytes the store holds.
    pub fn memory(&self) -> usize {
        self.records.capacity() * std::mem::size_of::<Record>()
            + self.bytes.capacity()
            + self
                .owners
                .iter()
                .map(|owner| owner.capacity() + std::mem::size_of::<Vec<u8>>())
                .sum::<usize>()
            + self
                .comments
                .values()
                .map(|comment| comment.capacity() + 48)
                .sum::<usize>()
    }
}
