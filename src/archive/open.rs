use crate::codec;
use crate::error::Error;
use crate::format::{self, Codec, Container, Format, Magic};
use std::fs::File;
use std::io::{self, Read, Write};
use std::path::Path;
use tempfile::TempPath;

const MAX_LAYERS: u32 = 2;

pub enum Opened {
    Tar(Box<dyn Read + Send>, Option<TempPath>),
    Raw(Box<dyn Read + Send>, Option<TempPath>),
    SevenZ(Option<TempPath>),
    Zip(Option<TempPath>),
}

pub fn open(path: &Path, hint: Option<Format>) -> Result<(Format, Opened), Error> {
    open_inner(path, hint, None)
}

/// As `open`, but the archive handle is wrapped so the bar can show how far
/// through the file the decoder is.
///
/// U2: the total is free here, unlike on the pack side — it is the size of the
/// archive on disk. Position is compressed bytes consumed *before* the
/// decoder, which is what a reader on this handle measures and what makes the
/// percentage honest for any codec.
///
/// A multi-volume set is spooled into one temporary file before this point, so
/// the size is the whole set rather than the part currently being read.
pub fn open_measured(
    path: &Path,
    hint: Option<Format>,
    progress: &crate::progress::Progress,
) -> Result<(Format, Opened), Error> {
    open_inner(path, hint, Some(progress))
}

fn open_inner(
    path: &Path,
    hint: Option<Format>,
    progress: Option<&crate::progress::Progress>,
) -> Result<(Format, Opened), Error> {
    let volume_temp = super::volume::spool(path)?;
    let input_path = volume_temp.as_deref().unwrap_or(path);
    let mut reader: Box<dyn Read + Send> = if path == Path::new("-") {
        // Nothing to measure against: stdin has no length. The spinner is the
        // honest display here.
        Box::new(io::stdin())
    } else {
        let file = File::open(input_path).map_err(|e| Error::io_path(path, e))?;
        match progress {
            Some(progress) => {
                if let Ok(meta) = file.metadata() {
                    progress.set_total_bytes(meta.len());
                }
                Box::new(progress.reader(file))
            }
            None => Box::new(file),
        }
    };
    let mut codec = Codec::None;
    let mut layers = 0u32;

    loop {
        let (magic, prefixed) = format::sniff(reader)
            .map_err(|e| Error::corrupt(format!("{}: {e}", path.display())))?;
        match magic {
            Magic::SevenZ => {
                return Ok((
                    Format {
                        container: Container::SevenZ,
                        codec: Codec::None,
                    },
                    Opened::SevenZ(volume_temp.or(spool_seekable(path, prefixed)?)),
                ));
            }
            Magic::Zip => {
                return Ok((
                    Format {
                        container: Container::Zip,
                        codec: Codec::None,
                    },
                    Opened::Zip(volume_temp.or(spool_seekable(path, prefixed)?)),
                ));
            }
            Magic::Zstd | Magic::Gzip | Magic::Xz | Magic::Bzip2 | Magic::Lz4 => {
                if codec != Codec::None {
                    return Err(Error::corrupt(
                        "nested compression exceeds the layer cap of 2",
                    ));
                }
                layers += 1;
                if layers > MAX_LAYERS {
                    return Err(Error::corrupt("too many nested layers"));
                }
                codec = match magic {
                    Magic::Zstd => Codec::Zstd,
                    Magic::Gzip => Codec::Gzip,
                    Magic::Xz => Codec::Xz,
                    Magic::Bzip2 => Codec::Bzip2,
                    Magic::Lz4 => Codec::Lz4,
                    _ => unreachable!(),
                };
                reader = codec::decoder(codec, Box::new(prefixed))
                    .map_err(|e| Error::corrupt(format!("{}: {e}", path.display())))?;
                continue;
            }
            Magic::Tar => {
                return Ok((
                    Format {
                        container: Container::Tar,
                        codec,
                    },
                    Opened::Tar(Box::new(prefixed), volume_temp),
                ));
            }
            Magic::Rar => {
                // Recognized on purpose. Saying "unrecognized archive format"
                // about a file that is plainly a RAR sends the reader looking
                // for a corrupt download; the truth is that `xc` cannot read
                // this format, and the message should say which one it is and
                // what does read it.
                // The path is the only untrusted part, so it is sanitized on
                // its own; `Error::corrupt` would otherwise escape this
                // message's own newlines along with it.
                let name = crate::error::safe_message(&path.display().to_string());
                // Exit 4, matching the "unrecognized archive format" this
                // replaces: it is the same class of answer — xc will not read
                // this file — and callers already branch on that code.
                return Err(Error::Corrupt(format!(
                    "{name}: this is a RAR archive, which xc cannot read\n  \
                     RAR decompression is proprietary, so xc has no reader for it\n  \
                     try: `unar {name}`, or `7z x {name}`"
                )));
            }
            Magic::Unknown => {
                reader = Box::new(prefixed);
                break;
            }
        }
    }

    // No tar magic. Extension / CLI hint is the tiebreak.
    let hinted = hint.or_else(|| Format::from_path(input_path));
    if codec == Codec::None
        && let Some(fmt) = hinted
    {
        match fmt.codec {
            Codec::Zstd | Codec::Gzip | Codec::Xz | Codec::Bzip2 | Codec::Lz4 => {
                codec = fmt.codec;
                reader = codec::decoder(codec, reader)
                    .map_err(|e| Error::corrupt(format!("{}: {e}", path.display())))?;
            }
            Codec::None if fmt.container == Container::SevenZ => {
                return Ok((
                    Format {
                        container: Container::SevenZ,
                        codec: Codec::None,
                    },
                    Opened::SevenZ(volume_temp.or(spool_seekable(path, reader)?)),
                ));
            }
            Codec::None if fmt.container == Container::Zip => {
                return Ok((
                    Format {
                        container: Container::Zip,
                        codec: Codec::None,
                    },
                    Opened::Zip(volume_temp.or(spool_seekable(path, reader)?)),
                ));
            }
            Codec::None => {}
        }
    }

    match hinted {
        Some(Format {
            container: Container::Tar,
            ..
        }) => Ok((
            Format {
                container: Container::Tar,
                codec,
            },
            Opened::Tar(reader, volume_temp),
        )),
        Some(Format {
            container: Container::SevenZ,
            ..
        }) => Ok((
            Format {
                container: Container::SevenZ,
                codec: Codec::None,
            },
            Opened::SevenZ(volume_temp),
        )),
        Some(Format {
            container: Container::Zip,
            ..
        }) => Ok((
            Format {
                container: Container::Zip,
                codec: Codec::None,
            },
            Opened::Zip(volume_temp),
        )),
        _ if codec != Codec::None => Ok((
            Format {
                container: Container::Raw,
                codec,
            },
            Opened::Raw(reader, volume_temp),
        )),
        Some(fmt) if fmt.codec != Codec::None => Ok((fmt, Opened::Raw(reader, volume_temp))),
        _ if path == Path::new("-") => Err(Error::usage(
            "stdin format is ambiguous; pass --format tar, tar.zst, tar.gz, tar.xz, zstd, gzip, xz, 7z, or zip",
        )),
        _ => Err(Error::corrupt(format!(
            "unrecognized archive format: {}",
            path.display()
        ))),
    }
}

const MAX_SEEKABLE_STDIN: u64 = 8 * 1024 * 1024 * 1024;

fn spool_seekable<R: Read>(path: &Path, mut reader: R) -> Result<Option<TempPath>, Error> {
    if path != Path::new("-") {
        return Ok(None);
    }
    let mut file = tempfile::NamedTempFile::new().map_err(Error::Io)?;
    let copied = io::copy(&mut reader.by_ref().take(MAX_SEEKABLE_STDIN + 1), &mut file)?;
    if copied > MAX_SEEKABLE_STDIN {
        return Err(Error::corrupt(format!(
            "stdin archive exceeds the {} GiB seekable-input spool limit",
            MAX_SEEKABLE_STDIN / (1024 * 1024 * 1024)
        )));
    }
    file.flush().map_err(Error::Io)?;
    Ok(Some(file.into_temp_path()))
}
