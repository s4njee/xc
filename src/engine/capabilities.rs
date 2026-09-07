//! What xc can do with each format, as data.
//!
//! A GUI has to build a suffix picker, decide whether to enable an encryption
//! card, and set the bounds on a level slider — all before any file exists.
//! Hard-coding that in the front end means it drifts from the engine the first
//! time a format changes; asking the engine means it cannot.
//!
//! The table below is the same one README's "ARCHIVE FORMATS" and "Level
//! ranges" sections describe, and `tests/engine.rs` checks the level numbers
//! against [`crate::plan::resolve_level`] and the profile numbers against
//! [`crate::profile::resolve`] rather than against a second copy of the list.

use crate::format::{Codec, Container};
use serde::Serialize;

/// Schema version for the capability document. Bumped when the *shape*
/// changes, not when a format is added.
pub const CAPABILITIES_SCHEMA_VERSION: &str = "xc.capabilities.v1";

/// A format, named the way a destination suffix names it.
///
/// This is the engine's own spelling rather than the command line's
/// [`crate::cli::ArchiveFormat`], because it has to carry the read-only
/// formats too: `rar` is a row in the capability table and can never be a
/// value of a "what shall I write" flag.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FormatId {
    Tar,
    #[serde(rename = "tar.zst")]
    TarZstd,
    #[serde(rename = "tar.gz")]
    TarGzip,
    #[serde(rename = "tar.xz")]
    TarXz,
    #[serde(rename = "tar.bz2")]
    TarBzip2,
    #[serde(rename = "tar.lz4")]
    TarLz4,
    #[serde(rename = "zst")]
    Zstd,
    #[serde(rename = "gz")]
    Gzip,
    #[serde(rename = "xz")]
    Xz,
    #[serde(rename = "bz2")]
    Bzip2,
    #[serde(rename = "lz4")]
    Lz4,
    #[serde(rename = "7z")]
    SevenZ,
    Zip,
    Rar,
    Cbz,
    Cb7,
    Cbr,
    Iso,
}

impl FormatId {
    /// The suffix, without a leading dot. Stable: xebra's IPC uses it as the
    /// wire name for a format.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tar => "tar",
            Self::TarZstd => "tar.zst",
            Self::TarGzip => "tar.gz",
            Self::TarXz => "tar.xz",
            Self::TarBzip2 => "tar.bz2",
            Self::TarLz4 => "tar.lz4",
            Self::Zstd => "zst",
            Self::Gzip => "gz",
            Self::Xz => "xz",
            Self::Bzip2 => "bz2",
            Self::Lz4 => "lz4",
            Self::SevenZ => "7z",
            Self::Zip => "zip",
            Self::Rar => "rar",
            Self::Cbz => "cbz",
            Self::Cb7 => "cb7",
            Self::Cbr => "cbr",
            Self::Iso => "iso",
        }
    }

    /// Parse a suffix, with or without a leading dot, case-insensitively.
    ///
    /// The short tar aliases (`tgz`, `tzst`, …) are accepted because they are
    /// the same format under another name, and because
    /// [`crate::format::Format::from_path`] already treats them that way.
    pub fn parse(value: &str) -> Option<Self> {
        let value = value
            .strip_prefix('.')
            .unwrap_or(value)
            .to_ascii_lowercase();
        Some(match value.as_str() {
            "tar" => Self::Tar,
            "tar.zst" | "tzst" => Self::TarZstd,
            "tar.gz" | "tgz" => Self::TarGzip,
            "tar.xz" | "txz" => Self::TarXz,
            "tar.bz2" | "tbz2" | "tbz" => Self::TarBzip2,
            "tar.lz4" | "tlz4" => Self::TarLz4,
            "zst" | "zstd" => Self::Zstd,
            "gz" | "gzip" => Self::Gzip,
            "xz" => Self::Xz,
            "bz2" | "bzip2" => Self::Bzip2,
            "lz4" => Self::Lz4,
            "7z" => Self::SevenZ,
            "zip" => Self::Zip,
            "rar" => Self::Rar,
            "cbz" => Self::Cbz,
            "cb7" => Self::Cb7,
            "cbr" => Self::Cbr,
            "iso" => Self::Iso,
            _ => return None,
        })
    }

    /// Infer the format from a destination path's suffix. `None` when the name
    /// says nothing, which is a usage error on the create side.
    pub fn from_path(path: &std::path::Path) -> Option<Self> {
        let name = path.file_name()?.to_str()?.to_ascii_lowercase();
        // Longest suffixes first: `.tar.gz` must not match `.gz`.
        const SUFFIXES: &[(&str, FormatId)] = &[
            (".tar.zst", FormatId::TarZstd),
            (".tar.gz", FormatId::TarGzip),
            (".tar.xz", FormatId::TarXz),
            (".tar.bz2", FormatId::TarBzip2),
            (".tar.lz4", FormatId::TarLz4),
            (".tzst", FormatId::TarZstd),
            (".tgz", FormatId::TarGzip),
            (".txz", FormatId::TarXz),
            (".tbz2", FormatId::TarBzip2),
            (".tbz", FormatId::TarBzip2),
            (".tlz4", FormatId::TarLz4),
            (".tar", FormatId::Tar),
            (".cbz", FormatId::Cbz),
            (".cb7", FormatId::Cb7),
            (".cbr", FormatId::Cbr),
            (".7z", FormatId::SevenZ),
            (".zip", FormatId::Zip),
            (".rar", FormatId::Rar),
            (".iso", FormatId::Iso),
            (".zst", FormatId::Zstd),
            (".gz", FormatId::Gzip),
            (".xz", FormatId::Xz),
            (".bz2", FormatId::Bzip2),
            (".lz4", FormatId::Lz4),
        ];
        SUFFIXES
            .iter()
            .find(|(suffix, _)| name.ends_with(suffix))
            .map(|(_, id)| *id)
    }

    /// The container and codec this format resolves to. `None` for the two
    /// rows that name a format xc cannot open at all as a container pair
    /// (`iso`) — everything else, including the read-only ones, has one.
    pub fn container_codec(self) -> Option<(Container, Codec)> {
        Some(match self {
            Self::Tar => (Container::Tar, Codec::None),
            Self::TarZstd => (Container::Tar, Codec::Zstd),
            Self::TarGzip => (Container::Tar, Codec::Gzip),
            Self::TarXz => (Container::Tar, Codec::Xz),
            Self::TarBzip2 => (Container::Tar, Codec::Bzip2),
            Self::TarLz4 => (Container::Tar, Codec::Lz4),
            Self::Zstd => (Container::Raw, Codec::Zstd),
            Self::Gzip => (Container::Raw, Codec::Gzip),
            Self::Xz => (Container::Raw, Codec::Xz),
            Self::Bzip2 => (Container::Raw, Codec::Bzip2),
            Self::Lz4 => (Container::Raw, Codec::Lz4),
            Self::SevenZ | Self::Cb7 => (Container::SevenZ, Codec::None),
            Self::Zip | Self::Cbz => (Container::Zip, Codec::None),
            Self::Rar | Self::Cbr => (Container::Rar, Codec::None),
            Self::Iso => return None,
        })
    }

    /// The command line's spelling of the same format, where one exists. The
    /// read-only formats have none, which is exactly why they cannot be asked
    /// for as a create target.
    pub fn as_archive_format(self) -> Option<crate::cli::ArchiveFormat> {
        use crate::cli::ArchiveFormat;
        Some(match self {
            Self::Tar => ArchiveFormat::Tar,
            Self::TarZstd => ArchiveFormat::TarZstd,
            Self::TarGzip => ArchiveFormat::TarGzip,
            Self::TarXz => ArchiveFormat::TarXz,
            Self::TarBzip2 => ArchiveFormat::TarBzip2,
            Self::TarLz4 => ArchiveFormat::TarLz4,
            Self::Zstd => ArchiveFormat::Zstd,
            Self::Gzip => ArchiveFormat::Gzip,
            Self::Xz => ArchiveFormat::Xz,
            Self::Bzip2 => ArchiveFormat::Bzip2,
            Self::Lz4 => ArchiveFormat::Lz4,
            // The comic-book suffixes are the same containers, and the writers
            // reach them through the destination name rather than through the
            // format flag.
            Self::SevenZ | Self::Cb7 => ArchiveFormat::SevenZ,
            Self::Zip | Self::Cbz => ArchiveFormat::Zip,
            Self::Rar | Self::Cbr | Self::Iso => return None,
        })
    }
}

impl std::fmt::Display for FormatId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The compression levels a format accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct LevelRange {
    pub min: i32,
    /// The highest level available without opting in to the ultra range.
    pub max: i32,
    /// zstd's 20–22, which cost memory out of proportion to the gain and are
    /// therefore a deliberate opt-in rather than a silent extension of `max`.
    pub ultra_max: Option<i32>,
    /// What xc uses when no level is given.
    pub default: i32,
}

/// The level each profile picks for this format.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ProfileLevels {
    pub fast: i32,
    pub balanced: i32,
    pub small: i32,
    pub portable: i32,
}

/// One row of the capability table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FormatCapability {
    pub id: FormatId,
    /// Every extension that means this format, first one canonical.
    pub extensions: &'static [&'static str],
    pub read: bool,
    pub write: bool,
    /// xc can write an encrypted archive of this format. Reading an encrypted
    /// one is a separate question — xc decrypts ZIP but will not encrypt it —
    /// so `decrypt` carries that half.
    pub encrypt: bool,
    pub decrypt: bool,
    /// The archive can be written as a numbered `NAME.001…` set. Reading a set
    /// works for every readable format, because the parts are reassembled
    /// before the container is ever opened.
    pub volumes: bool,
    /// More than one encoder thread does something. gzip and bzip2 refuse a
    /// thread count above one rather than accept and ignore it.
    pub threads: bool,
    pub levels: Option<LevelRange>,
    pub profile_levels: Option<ProfileLevels>,
    /// Why a row is not simply "yes to everything", in xc's own words.
    pub note: Option<&'static str>,
}

/// The whole table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Capabilities {
    pub schema_version: &'static str,
    pub formats: Vec<FormatCapability>,
}

impl Capabilities {
    pub fn get(&self, id: FormatId) -> Option<&FormatCapability> {
        self.formats.iter().find(|row| row.id == id)
    }

    /// The formats a create dialog may offer, in the order it should offer
    /// them: `tar.zst` is xc's own default and xebra's, so it comes first.
    pub fn writable(&self) -> impl Iterator<Item = &FormatCapability> {
        self.formats.iter().filter(|row| row.write)
    }
}

/// zstd, per README's "Level ranges by codec".
const ZSTD_LEVELS: LevelRange = LevelRange {
    min: 1,
    max: 19,
    ultra_max: Some(22),
    default: 3,
};
/// gzip and bzip2.
const NINE_LEVELS: LevelRange = LevelRange {
    min: 1,
    max: 9,
    ultra_max: None,
    default: 3,
};
/// xz, which accepts 0.
const XZ_LEVELS: LevelRange = LevelRange {
    min: 0,
    max: 9,
    ultra_max: None,
    default: 3,
};
/// The containers whose level is the container's own rather than a stream
/// codec's: 7z and ZIP both take 0–9 through the same resolver.
const CONTAINER_LEVELS: LevelRange = LevelRange {
    min: 0,
    max: 9,
    ultra_max: None,
    default: 3,
};

/// zstd's profile levels. The four numbers are the versioned profile contract
/// in [`crate::profile`], not a restatement of it: `tests/engine.rs` resolves
/// each profile and asserts these match.
const ZSTD_PROFILES: ProfileLevels = ProfileLevels {
    fast: 1,
    balanced: 11,
    small: 19,
    portable: 3,
};
/// Every other codec's profile levels.
const OTHER_PROFILES: ProfileLevels = ProfileLevels {
    fast: 1,
    balanced: 6,
    small: 9,
    portable: 6,
};

/// What xc can do with each format.
///
/// Static: no filesystem, no CPU count, no environment. Two calls in one
/// process return the same table, and so do two calls on different machines.
///
/// ```
/// let capabilities = xc::engine::capabilities();
/// for format in capabilities.writable() {
///     let levels = format
///         .levels
///         .map(|range| format!("{}..={}", range.min, range.max))
///         .unwrap_or_else(|| "-".to_string());
///     println!(
///         "{:<8} write encrypt={} volumes={} levels={levels}",
///         format.id.as_str(),
///         format.encrypt,
///         format.volumes,
///     );
/// }
/// // tar.zst is the default xebra offers first, so it must be writable.
/// let default = capabilities
///     .get(xc::engine::FormatId::TarZstd)
///     .expect("tar.zst is in the table");
/// assert!(default.write && default.read);
/// assert_eq!(default.levels.map(|range| range.max), Some(19));
/// ```
pub fn capabilities() -> Capabilities {
    use FormatId::*;
    let rows = vec![
        row(TarZstd, &["tar.zst", "tzst"])
            .rw()
            .volumes()
            .threads()
            .levels(ZSTD_LEVELS, ZSTD_PROFILES),
        row(SevenZ, &["7z"])
            .rw()
            .volumes()
            .threads()
            .encrypting()
            .levels(CONTAINER_LEVELS, OTHER_PROFILES)
            .note("AES-256; `encrypt file names too` is 7z header encryption"),
        row(Zip, &["zip"])
            .rw()
            .volumes()
            .levels(CONTAINER_LEVELS, OTHER_PROFILES)
            .decrypting()
            .note("xc reads encrypted ZIP but will not write one; choose 7z to encrypt"),
        row(TarGzip, &["tar.gz", "tgz"])
            .rw()
            .volumes()
            .levels(NINE_LEVELS, OTHER_PROFILES)
            .note("gzip has one encoder thread; a thread count above one is refused"),
        row(TarXz, &["tar.xz", "txz"])
            .rw()
            .volumes()
            .threads()
            .levels(XZ_LEVELS, OTHER_PROFILES)
            .note("more xz threads means more blocks and a larger archive"),
        row(TarBzip2, &["tar.bz2", "tbz2", "tbz"])
            .rw()
            .volumes()
            .levels(NINE_LEVELS, OTHER_PROFILES)
            .note("bzip2 has one encoder thread; a thread count above one is refused"),
        row(Tar, &["tar"])
            .rw()
            .volumes()
            .note("no compression; the level is recorded and unused"),
        row(Zstd, &["zst"])
            .rw()
            .volumes()
            .threads()
            .levels(ZSTD_LEVELS, ZSTD_PROFILES)
            .note("a raw stream holds exactly one file and no metadata"),
        row(Gzip, &["gz"])
            .rw()
            .volumes()
            .levels(NINE_LEVELS, OTHER_PROFILES)
            .note("a raw stream holds exactly one file and no metadata"),
        row(Xz, &["xz"])
            .rw()
            .volumes()
            .threads()
            .levels(XZ_LEVELS, OTHER_PROFILES)
            .note("a raw stream holds exactly one file and no metadata"),
        row(Bzip2, &["bz2"])
            .rw()
            .volumes()
            .levels(NINE_LEVELS, OTHER_PROFILES)
            .note("a raw stream holds exactly one file and no metadata"),
        row(Cbz, &["cbz"])
            .rw()
            .volumes()
            .levels(CONTAINER_LEVELS, OTHER_PROFILES)
            .decrypting()
            .note("a comic-book archive is an ordinary ZIP under another name"),
        row(Cb7, &["cb7"])
            .rw()
            .volumes()
            .threads()
            .encrypting()
            .levels(CONTAINER_LEVELS, OTHER_PROFILES)
            .note("a comic-book archive is an ordinary 7z under another name"),
        row(TarLz4, &["tar.lz4", "tlz4"])
            .readable()
            .note("lz4 is a read-only compatibility format; creating one is refused"),
        row(Lz4, &["lz4"])
            .readable()
            .note("lz4 is a read-only compatibility format; creating one is refused"),
        row(Rar, &["rar"]).readable().decrypting().note(
            "RAR compression is proprietary and can never be written; \
             reading needs the default-on `rar` feature",
        ),
        row(Cbr, &["cbr"])
            .readable()
            .decrypting()
            .note("a comic-book archive is an ordinary RAR under another name"),
        row(Iso, &["iso"]).note(
            "xc archives files; reading a filesystem image is a different job. \
             Named so a disc image is not reported as unrecognized",
        ),
    ];
    Capabilities {
        schema_version: CAPABILITIES_SCHEMA_VERSION,
        formats: rows,
    }
}

fn row(id: FormatId, extensions: &'static [&'static str]) -> FormatCapability {
    FormatCapability {
        id,
        extensions,
        read: false,
        write: false,
        encrypt: false,
        decrypt: false,
        volumes: false,
        threads: false,
        levels: None,
        profile_levels: None,
        note: None,
    }
}

impl FormatCapability {
    fn rw(mut self) -> Self {
        self.read = true;
        self.write = true;
        self
    }

    fn readable(mut self) -> Self {
        self.read = true;
        self
    }

    fn volumes(mut self) -> Self {
        self.volumes = true;
        self
    }

    fn threads(mut self) -> Self {
        self.threads = true;
        self
    }

    /// xc can write this format encrypted, which implies it can read one back.
    fn encrypting(mut self) -> Self {
        self.encrypt = true;
        self.decrypt = true;
        self
    }

    /// xc can open an encrypted archive of this format but never write one.
    fn decrypting(mut self) -> Self {
        self.decrypt = true;
        self
    }

    fn levels(mut self, levels: LevelRange, profiles: ProfileLevels) -> Self {
        self.levels = Some(levels);
        self.profile_levels = Some(profiles);
        self
    }

    fn note(mut self, note: &'static str) -> Self {
        self.note = Some(note);
        self
    }
}
