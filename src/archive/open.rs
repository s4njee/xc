use crate::codec;
use crate::error::Error;
use crate::format::{self, Codec, Container, Format, Magic};
use std::fs::File;
use std::io::Read;
use std::path::Path;

const MAX_LAYERS: u32 = 2;

pub enum Opened {
    Tar(Box<dyn Read + Send>),
    Raw(Box<dyn Read + Send>),
    SevenZ,
}

pub fn open(path: &Path, hint: Option<Format>) -> Result<(Format, Opened), Error> {
    let file = File::open(path).map_err(|e| Error::io_path(path, e))?;
    let mut reader: Box<dyn Read + Send> = Box::new(file);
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
                    Opened::SevenZ,
                ));
            }
            Magic::Zstd | Magic::Gzip | Magic::Xz => {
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
                    Opened::Tar(Box::new(prefixed)),
                ));
            }
            Magic::Unknown => {
                reader = Box::new(prefixed);
                break;
            }
        }
    }

    // No tar magic. Extension / CLI hint is the tiebreak.
    let hinted = hint.or_else(|| Format::from_path(path));
    if codec == Codec::None
        && let Some(fmt) = hinted
    {
        match fmt.codec {
            Codec::Zstd | Codec::Gzip | Codec::Xz => {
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
                    Opened::SevenZ,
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
            Opened::Tar(reader),
        )),
        Some(Format {
            container: Container::SevenZ,
            ..
        }) => Ok((
            Format {
                container: Container::SevenZ,
                codec: Codec::None,
            },
            Opened::SevenZ,
        )),
        _ if codec != Codec::None => Ok((
            Format {
                container: Container::Raw,
                codec,
            },
            Opened::Raw(reader),
        )),
        Some(fmt) if fmt.codec != Codec::None => Ok((fmt, Opened::Raw(reader))),
        _ => Err(Error::corrupt(format!(
            "unrecognized archive format: {}",
            path.display()
        ))),
    }
}
