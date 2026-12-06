use std::fs::File;
use std::io::{self, BufReader, Read, Seek, SeekFrom};

/// Optional access used only for discarding unread archive payload, never
/// for skipping a header that the parser has not yet seen.
pub(crate) trait Input: Read {
    fn skip_records(&mut self, _position: u64, _remaining: u64) -> io::Result<u64> {
        Ok(0)
    }

    fn rewind_prefix(&mut self) -> io::Result<bool> {
        Ok(false)
    }

    fn drain_after_read(&self) -> bool {
        true
    }

    /// Reads deliver at most one physical archive record at a time.
    fn physical_records(&self) -> bool {
        false
    }
}

impl Input for &mut dyn Input {
    fn skip_records(&mut self, position: u64, remaining: u64) -> io::Result<u64> {
        (**self).skip_records(position, remaining)
    }

    fn rewind_prefix(&mut self) -> io::Result<bool> {
        (**self).rewind_prefix()
    }

    fn drain_after_read(&self) -> bool {
        (**self).drain_after_read()
    }

    fn physical_records(&self) -> bool {
        (**self).physical_records()
    }
}

pub(crate) struct Stream<T>(pub T);

impl<T: Read> Read for Stream<T> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        self.0.read(output)
    }
}

impl<T: Read> Input for Stream<T> {}

pub(crate) trait MediaLength {
    fn media_length(&self) -> io::Result<u64>;
}

impl<R: MediaLength> MediaLength for &mut R {
    fn media_length(&self) -> io::Result<u64> {
        (**self).media_length()
    }
}

impl MediaLength for File {
    fn media_length(&self) -> io::Result<u64> {
        Ok(self.metadata()?.len())
    }
}

impl MediaLength for &File {
    fn media_length(&self) -> io::Result<u64> {
        (**self).media_length()
    }
}

pub(crate) struct Seekable<'a, R = File> {
    file: &'a mut BufReader<R>,
    origin: u64,
    record: u64,
}

impl<'a, R: Read + Seek> Seekable<'a, R> {
    pub fn new(file: &'a mut BufReader<R>, record: u64) -> io::Result<Self> {
        let origin = file.stream_position()?;
        Ok(Self {
            file,
            origin,
            record,
        })
    }
}

impl<R: Read> Read for Seekable<'_, R> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        self.file.read(output)
    }
}

impl<R: Read + Seek + MediaLength> Input for Seekable<'_, R> {
    fn skip_records(&mut self, position: u64, remaining: u64) -> io::Result<u64> {
        let partial = (self.record - position % self.record) % self.record;
        let records = remaining.saturating_sub(partial) / self.record;
        if records == 0 {
            return Ok(0);
        }
        let skipped = partial + records * self.record;
        let end = self
            .origin
            .checked_add(position)
            .and_then(|pos| pos.checked_add(skipped))
            .ok_or_else(|| io::Error::other("archive offset overflow"))?;
        if self.file.get_ref().media_length()? < end {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "truncated tar member",
            ));
        }
        self.file.seek(SeekFrom::Start(end))?;
        Ok(skipped)
    }

    fn rewind_prefix(&mut self) -> io::Result<bool> {
        self.file.seek(SeekFrom::Start(self.origin))?;
        Ok(true)
    }

    fn drain_after_read(&self) -> bool {
        false
    }
}
