use std::io::{self, Cursor, Read};
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    Zstd,
    Gzip,
    Xz,
    Bzip2,
    Lz4,
    None,
}

impl Codec {
    pub fn as_str(self) -> &'static str {
        match self {
            Codec::Zstd => "zstd",
            Codec::Gzip => "gzip",
            Codec::Xz => "xz",
            Codec::Bzip2 => "bzip2",
            Codec::Lz4 => "lz4",
            Codec::None => "none",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Container {
    Tar,
    Raw,
    SevenZ,
    Zip,
    /// Read-only. RAR compression is proprietary and cannot be implemented;
    /// creating one is refused in `plan`.
    Rar,
}

impl Container {
    pub fn as_str(self) -> &'static str {
        match self {
            Container::Tar => "tar",
            Container::Raw => "none",
            Container::SevenZ => "7z",
            Container::Zip => "zip",
            Container::Rar => "rar",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Format {
    pub container: Container,
    pub codec: Codec,
}

impl Format {
    pub fn describe(self) -> &'static str {
        match (self.container, self.codec) {
            (Container::Tar, Codec::Zstd) => "tar.zst",
            (Container::Tar, Codec::Gzip) => "tar.gz",
            (Container::Tar, Codec::Xz) => "tar.xz",
            (Container::Tar, Codec::Bzip2) => "tar.bz2",
            (Container::Tar, Codec::Lz4) => "tar.lz4",
            (Container::Tar, Codec::None) => "tar",
            (Container::Raw, Codec::Zstd) => "zst",
            (Container::Raw, Codec::Gzip) => "gz",
            (Container::Raw, Codec::Xz) => "xz",
            (Container::Raw, Codec::Bzip2) => "bz2",
            (Container::Raw, Codec::Lz4) => "lz4",
            (Container::Raw, Codec::None) => "raw",
            (Container::SevenZ, _) => "7z",
            (Container::Zip, _) => "zip",
            (Container::Rar, _) => "rar",
        }
    }

    pub fn from_path(path: &Path) -> Option<Self> {
        let name = path.file_name()?.to_str()?.to_ascii_lowercase();
        // Comic-book archives are ordinary ZIP, 7z and RAR containers under a
        // different extension. Reading them already worked, because the format
        // is sniffed from the magic bytes; naming them here is what stops
        // `--output book.cbz` from quietly writing a zstd stream to a file
        // called `.cbz`.
        if name.ends_with(".rar") || name.ends_with(".cbr") {
            return Some(Self {
                container: Container::Rar,
                codec: Codec::None,
            });
        }
        if name.ends_with(".cbz") {
            return Some(Self {
                container: Container::Zip,
                codec: Codec::None,
            });
        }
        if name.ends_with(".cb7") {
            return Some(Self {
                container: Container::SevenZ,
                codec: Codec::None,
            });
        }
        if name.ends_with(".tar.zst") || name.ends_with(".tzst") {
            return Some(Self {
                container: Container::Tar,
                codec: Codec::Zstd,
            });
        }
        if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
            return Some(Self {
                container: Container::Tar,
                codec: Codec::Gzip,
            });
        }
        if name.ends_with(".tar.xz") || name.ends_with(".txz") {
            return Some(Self {
                container: Container::Tar,
                codec: Codec::Xz,
            });
        }
        if name.ends_with(".tar.bz2") || name.ends_with(".tbz2") || name.ends_with(".tbz") {
            return Some(Self {
                container: Container::Tar,
                codec: Codec::Bzip2,
            });
        }
        if name.ends_with(".tar.lz4") || name.ends_with(".tlz4") {
            return Some(Self {
                container: Container::Tar,
                codec: Codec::Lz4,
            });
        }
        if name.ends_with(".tar") {
            return Some(Self {
                container: Container::Tar,
                codec: Codec::None,
            });
        }
        if name.ends_with(".zst") {
            return Some(Self {
                container: Container::Raw,
                codec: Codec::Zstd,
            });
        }
        if name.ends_with(".gz") {
            return Some(Self {
                container: Container::Raw,
                codec: Codec::Gzip,
            });
        }
        if name.ends_with(".xz") {
            return Some(Self {
                container: Container::Raw,
                codec: Codec::Xz,
            });
        }
        if name.ends_with(".bz2") {
            return Some(Self {
                container: Container::Raw,
                codec: Codec::Bzip2,
            });
        }
        if name.ends_with(".lz4") {
            return Some(Self {
                container: Container::Raw,
                codec: Codec::Lz4,
            });
        }
        if name.ends_with(".7z") {
            return Some(Self {
                container: Container::SevenZ,
                codec: Codec::None,
            });
        }
        if name.ends_with(".zip") {
            return Some(Self {
                container: Container::Zip,
                codec: Codec::None,
            });
        }
        None
    }

    /// True if `path` is an archive we would extract: known extension, or
    /// existing file whose magic we recognize. Used to diagnose one-path
    /// invocations that need an explicit `xc unpack` or `xc pack` intent.
    pub fn looks_like_archive(path: &Path) -> bool {
        if path == Path::new("-") {
            return true;
        }
        if Self::from_path(path).is_some() {
            return true;
        }
        let Ok(file) = std::fs::File::open(path) else {
            return false;
        };
        sniff(file)
            .map(|(magic, _)| magic != Magic::Unknown)
            .unwrap_or(false)
    }
}

pub const SNIFF_LEN: usize = 512;
const TAR_MAGIC_OFF: usize = 257;

pub const MAGIC_ZSTD: &[u8] = &[0x28, 0xB5, 0x2F, 0xFD];
pub const MAGIC_GZIP: &[u8] = &[0x1F, 0x8B];
pub const MAGIC_XZ: &[u8] = &[0xFD, 0x37, 0x7A, 0x58, 0x5A, 0x00];
pub const MAGIC_BZIP2: &[u8] = b"BZh";
pub const MAGIC_LZ4: &[u8] = &[0x04, 0x22, 0x4D, 0x18];
pub const MAGIC_7Z: &[u8] = &[0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C];
pub const MAGIC_ZIP_LOCAL: &[u8] = b"PK\x03\x04";
pub const MAGIC_ZIP_EMPTY: &[u8] = b"PK\x05\x06";
pub const MAGIC_ZIP_SPANNED: &[u8] = b"PK\x07\x08";
/// RAR 1.5 through 4.x. RAR 5 appends a further `0x01 0x00`, and both share
/// this prefix, so one constant recognizes the family.
pub const MAGIC_RAR: &[u8] = b"Rar!\x1a\x07";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Magic {
    Zstd,
    Gzip,
    Xz,
    Bzip2,
    Lz4,
    SevenZ,
    Zip,
    Tar,
    /// Recognized, and deliberately not readable. Carried so the error can say
    /// which format this is rather than calling it unrecognized — see
    /// `Format::unsupported_reason`.
    Rar,
    Unknown,
}

pub fn detect(prefix: &[u8]) -> Magic {
    if prefix.starts_with(MAGIC_ZSTD) {
        Magic::Zstd
    } else if prefix.starts_with(MAGIC_GZIP) {
        Magic::Gzip
    } else if prefix.starts_with(MAGIC_XZ) {
        Magic::Xz
    } else if prefix.starts_with(MAGIC_BZIP2) {
        Magic::Bzip2
    } else if prefix.starts_with(MAGIC_LZ4) {
        Magic::Lz4
    } else if prefix.starts_with(MAGIC_7Z) {
        Magic::SevenZ
    } else if prefix.starts_with(MAGIC_RAR) {
        Magic::Rar
    } else if prefix.starts_with(MAGIC_ZIP_LOCAL)
        || prefix.starts_with(MAGIC_ZIP_EMPTY)
        || prefix.starts_with(MAGIC_ZIP_SPANNED)
    {
        Magic::Zip
    } else if prefix.len() >= TAR_MAGIC_OFF + 5
        && &prefix[TAR_MAGIC_OFF..TAR_MAGIC_OFF + 5] == b"ustar"
    {
        Magic::Tar
    } else {
        Magic::Unknown
    }
}

/// Prefix + remainder so a sniff does not consume the stream.
pub struct Prefixed<R> {
    head: Cursor<Vec<u8>>,
    rest: R,
}

impl<R: Read> Read for Prefixed<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        match self.head.read(buf)? {
            0 => self.rest.read(buf),
            n => Ok(n),
        }
    }
}

pub fn sniff<R: Read>(mut reader: R) -> io::Result<(Magic, Prefixed<R>)> {
    let mut buf = vec![0u8; SNIFF_LEN];
    let mut got = 0;
    while got < buf.len() {
        match reader.read(&mut buf[got..])? {
            0 => break,
            n => got += n,
        }
    }
    buf.truncate(got);
    let magic = detect(&buf);
    Ok((
        magic,
        Prefixed {
            head: Cursor::new(buf),
            rest: reader,
        },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::path::PathBuf;

    fn infer(name: &str) -> Option<Format> {
        Format::from_path(&PathBuf::from(name))
    }

    #[test]
    fn compound_tar_extensions() {
        assert_eq!(
            infer("file.tar.zst"),
            Some(Format {
                container: Container::Tar,
                codec: Codec::Zstd
            })
        );
        assert_eq!(infer("FILE.TAR.ZST").map(|f| f.describe()), Some("tar.zst"));
        assert_eq!(infer("a.tgz").unwrap().describe(), "tar.gz");
        assert_eq!(infer("a.txz").unwrap().describe(), "tar.xz");
        assert_eq!(infer("a.tbz2").unwrap().describe(), "tar.bz2");
        assert_eq!(infer("a.tar.lz4").unwrap().describe(), "tar.lz4");
        assert_eq!(infer("a.tzst").unwrap().describe(), "tar.zst");
        assert_eq!(infer("a.tar").unwrap().describe(), "tar");
    }

    #[test]
    fn raw_and_sevenz() {
        assert_eq!(infer("big.bin.zst").unwrap().describe(), "zst");
        assert_eq!(infer("f.gz").unwrap().describe(), "gz");
        assert_eq!(infer("f.xz").unwrap().describe(), "xz");
        assert_eq!(infer("p.7z").unwrap().describe(), "7z");
        assert_eq!(infer("p.zip").unwrap().describe(), "zip");
        assert_eq!(infer("nope.bin"), None);
    }

    #[test]
    fn magic_bytes() {
        assert_eq!(detect(MAGIC_ZSTD), Magic::Zstd);
        assert_eq!(detect(MAGIC_GZIP), Magic::Gzip);
        assert_eq!(detect(MAGIC_BZIP2), Magic::Bzip2);
        assert_eq!(detect(MAGIC_LZ4), Magic::Lz4);
        assert_eq!(detect(MAGIC_XZ), Magic::Xz);
        assert_eq!(detect(MAGIC_7Z), Magic::SevenZ);
        assert_eq!(detect(MAGIC_ZIP_LOCAL), Magic::Zip);
        assert_eq!(detect(MAGIC_ZIP_EMPTY), Magic::Zip);
        let mut tar = vec![0u8; 262];
        tar[257..262].copy_from_slice(b"ustar");
        assert_eq!(detect(&tar), Magic::Tar);
        assert_eq!(detect(b"not an archive"), Magic::Unknown);
    }

    #[test]
    fn looks_like_archive_from_extension() {
        assert!(Format::looks_like_archive(&PathBuf::from("a.tar.zst")));
        assert!(Format::looks_like_archive(&PathBuf::from("p.7z")));
        assert!(!Format::looks_like_archive(&PathBuf::from("folder")));
        assert!(!Format::looks_like_archive(&PathBuf::from("notes.txt")));
    }

    #[test]
    fn sniff_pushes_prefix_back() {
        let mut src = MAGIC_ZSTD.to_vec();
        src.extend_from_slice(b"hello");
        let (magic, mut r) = sniff(std::io::Cursor::new(src)).unwrap();
        assert_eq!(magic, Magic::Zstd);
        let mut out = Vec::new();
        r.read_to_end(&mut out).unwrap();
        assert_eq!(&out[..4], MAGIC_ZSTD);
        assert_eq!(&out[4..], b"hello");
    }
}
