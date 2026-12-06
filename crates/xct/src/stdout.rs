//! Unbuffered archive payloads. Status must reflect a write failure even
//! when the last selected member is smaller than Rust stdout's buffer.
use anyhow::Result;
use std::fmt;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::AsFd;
use xc_core::tarball::Payload;

#[derive(Debug)]
pub(super) struct BrokenPipe;

impl fmt::Display for BrokenPipe {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("broken archive output pipe")
    }
}

impl std::error::Error for BrokenPipe {}

pub(super) struct Output {
    file: File,
    regular: bool,
}

pub(super) enum Failure {
    Write(io::Error),
    Short { written: usize, expected: usize },
    Seek { offset: u64, error: io::Error },
    Truncate(io::Error),
}

impl Output {
    pub(super) fn open() -> io::Result<Self> {
        let file = File::from(io::stdout().as_fd().try_clone_to_owned()?);
        let regular = file.metadata()?.is_file();
        Ok(Self { file, regular })
    }

    pub(super) fn member(&mut self, data: &mut Payload<'_>) -> Result<Option<Failure>> {
        let mut buffer = [0u8; 64 * 1024];
        if self.regular {
            if let Some(sparse) = data.sparse_output() {
                // GNU tar seeks from the beginning of stdout for each sparse
                // member when redirected to a file. On pipes it emits holes
                // as zero bytes and concatenates the logical contents.
                if let Err(error) = self.file.seek(SeekFrom::Start(0)) {
                    return Ok(Some(Failure::Seek { offset: 0, error }));
                }
                for extent in sparse.extents {
                    if let Err(error) = self.file.seek(SeekFrom::Start(extent.offset)) {
                        return Ok(Some(Failure::Seek {
                            offset: extent.offset,
                            error,
                        }));
                    }
                    let mut input = (&mut *sparse.data).take(extent.length);
                    if let Some(error) = self.copy(&mut input, &mut buffer)? {
                        return Ok(Some(error));
                    }
                    if input.limit() != 0 {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "truncated sparse extent",
                        )
                        .into());
                    }
                }
                if let Some(offset) = sparse.terminal_hole {
                    if let Err(error) = self.file.seek(SeekFrom::Start(offset)) {
                        return Ok(Some(Failure::Seek { offset, error }));
                    }
                    if let Err(error) = self.file.set_len(offset) {
                        return Ok(Some(Failure::Truncate(error)));
                    }
                }
                return Ok(None);
            }
        }
        self.copy(data, &mut buffer)
    }

    fn copy(&mut self, data: &mut dyn Read, buf: &mut [u8]) -> Result<Option<Failure>> {
        loop {
            xc_core::check_interrupt()?;
            let len = match data.read(buf) {
                Ok(0) => return Ok(None),
                Ok(len) => len,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.into()),
            };
            let mut written = 0;
            while written < len {
                match self.file.write(&buf[written..len]) {
                    Ok(0) => {
                        return Ok(Some(Failure::Short {
                            written,
                            expected: len,
                        }));
                    }
                    Ok(n) => written += n,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                        xc_core::check_interrupt()?
                    }
                    Err(error) if error.kind() == io::ErrorKind::BrokenPipe => {
                        return Err(BrokenPipe.into());
                    }
                    Err(error) if written == 0 => return Ok(Some(Failure::Write(error))),
                    Err(_) => {
                        return Ok(Some(Failure::Short {
                            written,
                            expected: len,
                        }));
                    }
                }
            }
        }
    }
}
