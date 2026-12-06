//! GNU -T records. A NUL in a newline-delimited list changes the separator
//! for the rest of that list, without changing how its names are interpreted.
use super::{Arity, Options, Spec, SplitByte, Warning, catalog, fatal, listing, unquote};
use anyhow::Result;
use std::borrow::Cow;
use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read};
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub(super) enum Notice {
    Nul(PathBuf),
    Repeated {
        path: PathBuf,
        origin: String,
        previous: String,
    },
    Unrecognized(PathBuf, usize),
}

impl Notice {
    pub(super) fn print(&self, warn_nul: bool) {
        match self {
            Self::Nul(path) if warn_nul => {
                eprintln!(
                    "xct: {}: file name read contains nul character",
                    path.display()
                );
            }
            Self::Nul(_) => {}
            Self::Repeated {
                path,
                origin,
                previous,
            } => eprintln!(
                "xct: {}: file list requested from {origin} already read from {previous}",
                path.display(),
            ),
            Self::Unrecognized(path, line) => {
                eprintln!("xct: {}:{line}: unrecognized option", path.display());
            }
        }
    }

    fn is_error(&self) -> bool {
        !matches!(self, Self::Nul(_))
    }
}

pub(super) fn notice(options: &mut Options, notice: Notice, eager: bool) {
    options.file_list_errors |= notice.is_error();
    if eager {
        options.file_list_notices.push(notice);
    } else {
        notice.print(options.warnings.enabled(Warning::FilenameWithNuls));
    }
}

pub(super) fn name(bytes: &[u8], literal: bool, decode: bool) -> Cow<'_, [u8]> {
    if literal || !decode {
        Cow::Borrowed(bytes)
    } else {
        let mut name = unquote(bytes);
        // The reference passes its decoded names around as C strings.
        if let Some(end) = name.iter().position(|&b| b == 0) {
            name.to_mut().truncate(end);
        }
        name
    }
}

pub(super) fn selection_option(spec: &Spec) -> bool {
    matches!(
        spec.key,
        "add-file"
            | "anchored"
            | "no-anchored"
            | "directory"
            | "exclude"
            | "exclude-from"
            | "exclude-backups"
            | "exclude-vcs"
            | "exclude-caches"
            | "exclude-caches-all"
            | "exclude-caches-under"
            | "exclude-tag"
            | "exclude-tag-all"
            | "exclude-tag-under"
            | "exclude-ignore"
            | "exclude-ignore-recursive"
            | "exclude-vcs-ignores"
            | "files-from"
            | "ignore-case"
            | "no-ignore-case"
            | "no-null"
            | "no-recursion"
            | "no-unquote"
            | "no-verbatim-files-from"
            | "no-wildcards"
            | "no-wildcards-match-slash"
            | "null"
            | "recursion"
            | "unquote"
            | "verbatim-files-from"
            | "wildcards"
            | "wildcards-match-slash"
    )
}

// Each directive line is a separate invocation of the file-selection
// parser. An unknown option ends this line, not the enclosing file list.
pub(super) fn directive(
    record: &[u8],
    mut apply: impl FnMut(&'static Spec, Option<OsString>) -> Result<()>,
) -> Result<bool> {
    let words = shlex::bytes::split(record).ok_or_else(|| {
        fatal(format!(
            "cannot split string '{}': missing closing quote",
            String::from_utf8_lossy(record)
        ))
    })?;
    let mut words = VecDeque::from(words);
    while let Some(word) = words.pop_front() {
        if word == b"--" && words.is_empty() {
            return Ok(true);
        }
        let (spec, attached) =
            if let Some(long) = word.strip_prefix(b"--").filter(|w| !w.is_empty()) {
                let (key, value) = long.split_once_byte(b'=');
                let Some(spec) = std::str::from_utf8(key)
                    .ok()
                    .and_then(|key| catalog::long_for(key, selection_option).ok())
                else {
                    return Ok(false);
                };
                (spec, value.map(<[u8]>::to_vec))
            } else if word.starts_with(b"-") && word.len() > 1 && word != b"--" {
                let Some(spec) = catalog::short(char::from(word[1]))
                    .ok()
                    .filter(|spec| selection_option(spec))
                else {
                    return Ok(false);
                };
                let rest = &word[2..];
                (spec, (!rest.is_empty()).then(|| rest.to_vec()))
            } else {
                return Err(fatal("unhandled positional option 0"));
            };
        let value = match spec.arity {
            Arity::Required => {
                let Some(value) = attached.or_else(|| words.pop_front()) else {
                    return Ok(false);
                };
                Some(OsString::from_vec(value))
            }
            Arity::None if attached.is_none() => None,
            _ => return Ok(false),
        };
        apply(spec, value)?;
    }
    Ok(true)
}

pub(super) struct Records {
    pub path: PathBuf,
    pub literal: bool,
    pub line: usize,
    separator: u8,
    input: BufReader<Box<dyn Read>>,
}

impl Records {
    pub(super) fn open(
        options: &mut Options,
        path: PathBuf,
        origin: &str,
        eager: bool,
    ) -> Result<Option<Self>> {
        let input: Box<dyn Read> = if path == Path::new("-") {
            options.claim_list_stdin("-T")?;
            Box::new(io::stdin())
        } else {
            let meta = fs::metadata(&path).map_err(|error| {
                fatal(format!(
                    "{}: Cannot stat: {}",
                    path.display(),
                    listing::io_reason(&error)
                ))
            })?;
            let key = (meta.dev(), meta.ino());
            if let Some(previous) = options.file_lists.get(&key).cloned() {
                notice(
                    options,
                    Notice::Repeated {
                        path,
                        origin: origin.to_owned(),
                        previous,
                    },
                    eager,
                );
                return Ok(None);
            }
            let input = File::open(&path).map_err(|error| listing::open_error(&path, error))?;
            options.file_lists.insert(key, origin.to_owned());
            Box::new(input)
        };
        Ok(Some(Self {
            path,
            literal: options.verbatim,
            line: 0,
            separator: if options.null { 0 } else { b'\n' },
            input: BufReader::new(input),
        }))
    }

    pub(super) fn next(&mut self, options: &mut Options, eager: bool) -> Result<Option<Vec<u8>>> {
        let mut record = Vec::new();
        self.line += 1;
        loop {
            xc_core::check_interrupt()?;
            let bytes = match self.input.fill_buf() {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                // GNU treats an opened directory used as a file list as empty.
                Err(error) if error.kind() == io::ErrorKind::IsADirectory => return Ok(None),
                Err(error) => return Err(error.into()),
            };
            if bytes.is_empty() {
                return Ok((!record.is_empty()).then_some(record));
            }
            if let Some(end) = bytes.iter().position(|&b| b == self.separator || b == 0) {
                let switched = bytes[end] != self.separator;
                record.extend_from_slice(&bytes[..end]);
                self.input.consume(end + 1);
                if switched {
                    self.separator = 0;
                    notice(options, Notice::Nul(self.path.clone()), eager);
                }
                return Ok(Some(record));
            }
            let len = bytes.len();
            record.extend_from_slice(bytes);
            self.input.consume(len);
        }
    }
}
