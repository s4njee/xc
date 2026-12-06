use crate::entry::SourceFailure;
use std::io::{self, Read};

/// Finish the payload promised by an emitted header, even if its source
/// stops early. Only errors from the reader are handled here. The archive
/// builder remains responsible for reporting all output errors.
pub(super) struct Complete<R> {
    input: R,
    remaining: u64,
    offset: u64,
    pub(super) failure: Option<SourceFailure>,
}

impl<R> Complete<R> {
    pub(super) fn new(input: R, size: u64) -> Self {
        Self {
            input,
            remaining: size,
            offset: 0,
            failure: None,
        }
    }
}

impl<R: Read> Read for Complete<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        crate::check_interrupt()?;
        let size = self.remaining.min(buffer.len() as u64) as usize;
        if size == 0 {
            return Ok(0);
        }
        let data = &mut buffer[..size];
        if self.failure.is_none() {
            loop {
                match self.input.read(data) {
                    Ok(0) => self.failure = Some(SourceFailure::Shrunk(self.remaining)),
                    Ok(n) => {
                        self.offset += n as u64;
                        self.remaining -= n as u64;
                        return Ok(n);
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                        crate::check_interrupt()?;
                        continue;
                    }
                    Err(error) => {
                        crate::check_interrupt()?;
                        self.failure = Some(SourceFailure::Read {
                            error,
                            offset: self.offset,
                            requested: size,
                        });
                    }
                }
                break;
            }
        }
        data.fill(0);
        self.remaining -= size as u64;
        Ok(size)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FailAfterPrefix;

    impl Read for FailAfterPrefix {
        fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::from_raw_os_error(libc::EIO))
        }
    }

    #[test]
    fn completion_preserves_prefix_and_limits_zero_fill() {
        let mut short = Complete::new(&b"data"[..], 11);
        let mut actual = Vec::new();
        short.read_to_end(&mut actual).unwrap();
        assert_eq!(actual, b"data\0\0\0\0\0\0\0");
        assert!(matches!(short.failure, Some(SourceFailure::Shrunk(7))));

        let input = (&b"data"[..]).chain(FailAfterPrefix);
        let mut failed = Complete::new(input, 11);
        actual.clear();
        failed.read_to_end(&mut actual).unwrap();
        assert_eq!(actual, b"data\0\0\0\0\0\0\0");
        assert!(matches!(
            failed.failure,
            Some(SourceFailure::Read {
                offset: 4,
                requested: 7,
                ..
            })
        ));
    }
}
