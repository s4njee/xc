//! Per-member confirmation, independent from the archive's input and output.
use super::{Action, Listing, Options, listing};
use anyhow::{Context, Result};
use std::cell::RefCell;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

#[derive(Debug)]
pub(super) struct Failed(anyhow::Error);

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:#}", self.0)
    }
}

impl std::error::Error for Failed {}

enum Input {
    Stdin,
    Tty(BufReader<File>),
}

#[derive(Default)]
struct Replies {
    input: Option<Input>,
    eof: bool,
    line: Vec<u8>,
}

pub(super) struct Confirm<'a> {
    enabled: bool,
    use_tty: bool,
    listing: &'a Listing,
    replies: RefCell<Replies>,
}

impl<'a> Confirm<'a> {
    pub fn new(options: &Options, archive: &Path, action: Action, listing: &'a Listing) -> Self {
        Self {
            enabled: options.interactive,
            use_tty: options.stdin_user.is_some()
                || (action != Action::Create && archive == Path::new("-")),
            listing,
            replies: RefCell::default(),
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn ask(&self, action: &str, name: &Path) -> Result<bool> {
        if !self.enabled {
            return Ok(true);
        }
        self.prompt(action, name)
            .map_err(|error| Failed(error).into())
    }

    fn prompt(&self, action: &str, name: &Path) -> Result<bool> {
        let mut replies = self.replies.borrow_mut();
        let Replies { input, eof, line } = &mut *replies;
        if input.is_none() {
            *input = Some(if self.use_tty {
                let path = Path::new("/dev/tty");
                Input::Tty(BufReader::new(
                    File::open(path).map_err(|error| listing::open_error(path, error))?,
                ))
            } else {
                Input::Stdin
            });
        }
        let mut output = self.listing;
        write!(output, "{action} '")?;
        for &byte in name.as_os_str().as_bytes() {
            match byte {
                b'\'' => output.write_all(b"\\'")?,
                b'\n' => output.write_all(b"\\n")?,
                b'\r' => output.write_all(b"\\r")?,
                b'\t' => output.write_all(b"\\t")?,
                7 => output.write_all(b"\\a")?,
                8 => output.write_all(b"\\b")?,
                11 => output.write_all(b"\\v")?,
                12 => output.write_all(b"\\f")?,
                b' '..=b'~' => output.write_all(&[byte])?,
                _ => write!(output, "\\{byte:03o}")?,
            }
        }
        output.write_all(b"'?")?;
        output.flush()?;
        if !*eof {
            line.clear();
            let read = match input.as_mut().expect("opened confirmation input") {
                Input::Stdin => io::stdin().lock().read_until(b'\n', line),
                Input::Tty(input) => input.read_until(b'\n', line),
            }
            .context("reading confirmation response")?;
            *eof = read == 0;
        }
        if *eof {
            output.write_all(b"\n")?;
            output.flush()?;
            return Ok(false);
        }
        Ok(matches!(line.first(), Some(b'y' | b'Y')))
    }
}
