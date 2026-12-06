//! Preserve the wire bytes of a selected tar member without buffering its body.
use super::input::Input;
use crate::error::{Result, ensure};
use std::cell::RefCell;
use std::io::{self, Read, Write};

// The reader also bounds each metadata record and the number of sparse
// extents. This limits their combined raw prefix for the filter.
const MAX_PREFIX: usize = 128 * 1024 * 1024;

pub enum FilterEvent {
    Rewrite { prefix: u64 },
    BeforeWrite,
    AfterWrite(u64),
    RetryAtEof,
    FinishInput,
    Unchanged,
}

pub(crate) type PrefixCopy<'a> = dyn Fn(u64, &mut dyn Write, &mut [u8]) -> io::Result<()> + 'a;

#[derive(Default)]
pub struct FilterIo<'a> {
    /// Named archives can copy untouched records directly from the original
    /// file when a rewrite starts. Pipes have to pass them through as read.
    pub copy_prefix: Option<&'a PrefixCopy<'a>>,
    pub report: Option<&'a dyn Fn(FilterEvent) -> io::Result<()>>,
}

pub(super) struct Tape<'a> {
    output: &'a mut dyn Write,
    prefix: Vec<u8>,
    position: u64,
    remaining: u64,
    keep: bool,
    record: Vec<u8>,
    record_size: usize,
    rewriting: bool,
    io: FilterIo<'a>,
    passthrough: Vec<u8>,
}

impl<'a> Tape<'a> {
    pub fn new(output: &'a mut dyn Write, record_size: usize, io: FilterIo<'a>) -> Self {
        Self {
            output,
            prefix: Vec::new(),
            position: 0,
            remaining: 0,
            keep: false,
            record: Vec::new(),
            record_size,
            rewriting: false,
            io,
            passthrough: Vec::new(),
        }
    }

    fn event(&self, event: FilterEvent) -> io::Result<()> {
        self.io.report.map_or(Ok(()), |report| report(event))
    }

    fn flush_passed(&mut self) -> io::Result<()> {
        self.output.write_all(&self.passthrough)?;
        self.passthrough.clear();
        Ok(())
    }

    fn emit(&mut self, bytes: &[u8]) -> io::Result<()> {
        if self.io.report.is_none() {
            return self.output.write_all(bytes);
        }
        for record in bytes.chunks_exact(self.record_size) {
            if self.rewriting {
                self.event(FilterEvent::BeforeWrite)?;
                self.output.write_all(record)?;
                self.event(FilterEvent::AfterWrite(record.len() as u64))?;
            } else {
                // GNU's stream filter passes a record on when starting the
                // next input record, after that record's read checkpoint.
                self.flush_passed()?;
                self.passthrough.extend_from_slice(record);
            }
        }
        Ok(())
    }

    fn write_records(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        if !self.rewriting && self.io.copy_prefix.is_some() {
            return Ok(());
        }
        if !self.record.is_empty() {
            let n = (self.record_size - self.record.len()).min(bytes.len());
            let (head, tail) = bytes.split_at(n);
            self.record.extend_from_slice(head);
            bytes = tail;
            if self.record.len() == self.record_size {
                self.emit_pending()?;
            }
        }
        let complete = bytes.len() - bytes.len() % self.record_size;
        self.emit(&bytes[..complete])?;
        self.record.extend_from_slice(&bytes[complete..]);
        Ok(())
    }

    fn emit_pending(&mut self) -> io::Result<()> {
        let mut record = std::mem::take(&mut self.record);
        self.emit(&record)?;
        record.clear();
        self.record = record;
        Ok(())
    }

    fn capture(&mut self, bytes: &[u8]) -> io::Result<()> {
        if !self.passthrough.is_empty() && self.position % self.record_size as u64 == 0 {
            self.flush_passed()?;
        }
        self.position = self
            .position
            .checked_add(bytes.len() as u64)
            .ok_or_else(|| io::Error::other("archive offset overflow"))?;
        let n = self.remaining.min(bytes.len() as u64) as usize;
        if n > 0 && self.keep {
            self.write_records(&bytes[..n])?;
        }
        self.remaining -= n as u64;
        let prefix = &bytes[n..];
        if prefix.len() > MAX_PREFIX - self.prefix.len() {
            return Err(io::Error::other("tar member prefix exceeds 128 MiB"));
        }
        self.prefix.extend_from_slice(prefix);
        Ok(())
    }

    pub fn member(&mut self, start: u64, end: u64, keep: bool, rewrite: bool) -> Result<()> {
        ensure!(
            self.remaining == 0
                && self.position.checked_sub(start) == Some(self.prefix.len() as u64)
                && end >= self.position,
            "tar filter lost track of the member's stored records"
        );
        if !self.rewriting && (rewrite || !keep) {
            self.flush_passed()?;
            let boundary = start / self.record_size as u64 * self.record_size as u64;
            self.event(FilterEvent::Rewrite { prefix: boundary })?;
            if let Some(copy_prefix) = self.io.copy_prefix {
                self.record.resize((start - boundary) as usize, 0);
                copy_prefix(boundary, self.output, &mut self.record)?;
            }
            self.rewriting = true;
        }
        self.keep = keep;
        self.remaining = end - self.position;
        self.release_prefix(keep)?;
        Ok(())
    }

    pub fn ignored_zero(&mut self) -> Result<()> {
        ensure!(
            self.remaining == 0 && self.prefix.len() == 512,
            "zero block interrupts a tar member's extensions"
        );
        // Before starting a rewrite GNU copies the input as read; after
        // that it compacts the output by dropping ignored zero blocks.
        self.release_prefix(!self.rewriting)?;
        Ok(())
    }

    pub fn end_of_input(&self) -> io::Result<()> {
        // GNU delete's rewrite loop eagerly requests a record, then asks the
        // header reader for one at EOF as well. Both requests run checkpoints.
        if self.rewriting {
            self.event(FilterEvent::RetryAtEof)?;
        }
        Ok(())
    }

    fn release_prefix(&mut self, keep: bool) -> io::Result<()> {
        let mut prefix = std::mem::take(&mut self.prefix);
        if keep {
            self.write_records(&prefix)?;
        }
        prefix.clear();
        self.prefix = prefix;
        Ok(())
    }

    pub fn finish(mut self) -> Result<bool> {
        if self.remaining != 0 {
            return Err(crate::Error::truncated("truncated tar member"));
        }
        self.event(FilterEvent::FinishInput)?;
        if self.rewriting {
            self.write_records(&[0; 1024])?;
            if !self.record.is_empty() {
                self.record.resize(self.record_size, 0);
                self.emit_pending()?;
            }
        } else {
            self.flush_passed()?;
            self.event(FilterEvent::Unchanged)?;
        }
        // Without a rewrite GNU only passes on complete records before the
        // end marker. It does not flush the short tail or generate an EOT.
        self.output.flush()?;
        Ok(self.rewriting)
    }

    fn may_skip(&self) -> bool {
        self.keep && !self.rewriting && self.io.copy_prefix.is_some()
    }

    fn skipped(&mut self, bytes: u64) -> io::Result<()> {
        self.remaining = self
            .remaining
            .checked_sub(bytes)
            .ok_or_else(|| io::Error::other("invalid tar filter skip"))?;
        self.position = self
            .position
            .checked_add(bytes)
            .ok_or_else(|| io::Error::other("archive offset overflow"))?;
        Ok(())
    }
}

pub(super) struct Capture<'a, 'out, R> {
    pub input: R,
    pub tape: &'a RefCell<Tape<'out>>,
}

impl<R: Read> Read for Capture<'_, '_, R> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let n = self.input.read(bytes)?;
        self.tape.borrow_mut().capture(&bytes[..n])?;
        Ok(n)
    }
}

impl<R: Input> Input for Capture<'_, '_, R> {
    fn skip_records(&mut self, position: u64, remaining: u64) -> io::Result<u64> {
        if !self.tape.borrow().may_skip() {
            return Ok(0);
        }
        let skipped = self.input.skip_records(position, remaining)?;
        self.tape.borrow_mut().skipped(skipped)?;
        Ok(skipped)
    }
}
