//! What each format can do, in this build and on this machine (backlog
//! API-8).
//!
//! A GUI asks before it offers an option: whether a format can be created
//! here, which levels it takes, whether it can be encrypted or written to a
//! pipe, and whether the helper it needs is installed. [`Format::support`]
//! answers for a format; [`of_archive`] answers for an archive on disk.
//! Request validation ([`crate::job::Request::validate`]) checks requests
//! against the same data, and the format matrix in `docs/formats.md` is
//! generated from it, so the three cannot disagree.
//!
//! # Example
//!
//! ```
//! use xc_core::archive::Format;
//! use xc_core::codec::Filter;
//!
//! let gzip = Format::Tar(Filter::Gzip).support();
//! assert!(gzip.create.is_available());
//! let levels = gzip.levels.expect("gzip takes levels");
//! assert!(levels.contains(9) && !levels.contains(42));
//!
//! // What the RAR offer depends on: the build and an installed `rar`.
//! let rar = Format::Rar.support();
//! if !rar.create.is_available() {
//!     println!("RAR creation is off: {:?}", rar.create);
//! }
//! ```

use crate::archive::{Format, Metadata, ReadAccess, WriteAccess};
use crate::codec::Filter;
use crate::error::{Context, Result};
use crate::{Error, ErrorKind};
use serde::{Deserialize, Serialize};
use std::fs;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Whether something can be done, and if not, why not.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
#[non_exhaustive]
pub enum Availability {
    /// It can be done.
    Available,
    /// This build was compiled without the Cargo feature that provides it.
    NotInBuild {
        /// The Cargo feature that provides it.
        feature: String,
    },
    /// It needs an external program that is not installed.
    HelperMissing {
        /// The program's name.
        helper: String,
    },
    /// The format allows it, but xc does not do it yet. `story` is the
    /// backlog story that adds it.
    NotImplemented {
        /// The backlog story, such as `ENC-1`.
        story: String,
    },
    /// The format cannot do it.
    Unsupported,
}

impl Availability {
    /// Whether it can be done now.
    pub fn is_available(&self) -> bool {
        matches!(self, Self::Available)
    }

    fn not_in_build(feature: &str) -> Self {
        Self::NotInBuild {
            feature: feature.into(),
        }
    }

    fn not_implemented(story: &str) -> Self {
        Self::NotImplemented {
            story: story.into(),
        }
    }
}

/// The compression levels a format accepts when it is created.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Levels {
    /// The lowest level.
    pub min: u32,
    /// The highest level.
    pub max: u32,
    /// The level used when a request gives none.
    pub default: u32,
    /// What a level measures.
    pub unit: LevelUnit,
}

impl Levels {
    /// Whether `level` is accepted.
    pub fn contains(self, level: u32) -> bool {
        (self.min..=self.max).contains(&level)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// What a compression level measures.
pub enum LevelUnit {
    /// Higher is smaller and slower.
    Effort,
    /// The block size in MiB (bzip3).
    BlockMib,
}

/// Whether the archives xc writes compress members together.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Solid {
    /// Each member is compressed on its own, so one can be read without
    /// decompressing the others.
    Never,
    /// Members are compressed as one stream.
    Always,
}

/// Where a job can read the format from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadFrom {
    /// Any stream, including standard input or a pipe.
    Stream,
    /// Only a named, seekable file.
    SeekableFile,
}

/// How a job writes the format.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WriteTo {
    /// Straight to the output, which can be a pipe.
    Stream,
    /// To the output, but compressed data may be held back until the end.
    BufferedStream,
    /// A helper program writes it in a temporary directory, which is then
    /// copied to the output.
    Staged,
}

/// A piece of file metadata an archive can hold.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Attribute {
    /// Permission bits.
    Mode,
    /// The modification time.
    ModifiedTime,
    /// The owning user and group.
    Owner,
    /// Symbolic links, as links.
    Symlinks,
    /// Hard links, as links rather than copies.
    Hardlinks,
}

/// An external program a format needs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Helper {
    /// The program's name, such as `rar`.
    pub name: String,
    /// Where it was found; none when it is missing or was not looked for.
    pub path: Option<PathBuf>,
    /// The version it reports, when it reports one.
    pub version: Option<String>,
}

/// Everything a format can do here.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Support {
    /// The format described.
    pub format: Format,
    /// Creating an archive.
    pub create: Availability,
    /// Listing its members.
    pub list: Availability,
    /// Extracting it.
    pub extract: Availability,
    /// Testing its integrity.
    pub test: Availability,
    /// Adding, removing or renaming members in place.
    pub edit: Availability,
    /// Converting another archive into this format.
    pub convert: Availability,
    /// Reading encrypted archives or members.
    pub read_encrypted: Availability,
    /// Creating encrypted archives.
    pub write_encrypted: Availability,
    /// Archives split into volumes.
    pub volumes: Availability,
    /// Levels for create and convert; none when the format takes no level.
    pub levels: Option<Levels>,
    /// The compression methods xc writes.
    pub methods: Vec<String>,
    /// Whether the archives xc writes are solid.
    pub solid: Solid,
    /// What a job can read the format from.
    pub read_from: ReadFrom,
    /// How a job writes it.
    pub write_to: WriteTo,
    /// Metadata xc restores when it extracts.
    pub read_metadata: Vec<Attribute>,
    /// Metadata xc stores when it creates.
    pub write_metadata: Vec<Attribute>,
    /// The program needed to create the format, if any.
    pub helper: Option<Helper>,
}

/// What the build contains and what is installed: the inputs to
/// [`Format::support_with`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Build {
    /// The `libarchive` feature: ZIP, 7z and RAR.
    pub libarchive: bool,
    /// The `rar-create` feature: creating RAR with RARLAB `rar`.
    pub rar_create: bool,
    /// The `experimental-bzip3` feature.
    pub bzip3: bool,
    /// Whether RARLAB `rar` is installed.
    pub rar: HelperState,
}

/// What is known about a helper program.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HelperState {
    /// Not looked for. Operations that need it count as available.
    Unknown,
    /// Looked for and not found.
    Missing,
    /// Found, with its path and version.
    Found(Helper),
}

impl Build {
    /// The compiled-in features, without looking for helpers. Does no I/O.
    pub const fn compiled() -> Self {
        Self {
            libarchive: cfg!(feature = "libarchive"),
            rar_create: cfg!(feature = "rar-create"),
            bzip3: cfg!(feature = "experimental-bzip3"),
            rar: HelperState::Unknown,
        }
    }

    /// The compiled-in features and the helpers on `PATH`. Runs each helper
    /// found to ask its version.
    pub fn current() -> Self {
        Self {
            rar: if cfg!(feature = "rar-create") {
                find_rar()
            } else {
                HelperState::Unknown
            },
            ..Self::compiled()
        }
    }

    /// Every feature, with every helper present: what xc can do at best.
    /// The documentation's format matrix shows this.
    pub fn full() -> Self {
        Self {
            libarchive: true,
            rar_create: true,
            bzip3: true,
            rar: HelperState::Unknown,
        }
    }
}

/// The formats xc knows, in the order the documentation lists them.
pub fn formats() -> Vec<Format> {
    let mut formats: Vec<Format> = [
        Filter::None,
        Filter::Gzip,
        Filter::Bzip2,
        Filter::Bzip3,
        Filter::Xz,
        Filter::Zstd,
    ]
    .into_iter()
    .map(Format::Tar)
    .collect();
    formats.extend([Format::Zip, Format::SevenZip, Format::Rar]);
    formats
}

/// Every format's support in this build and on this machine.
pub fn all() -> Vec<Support> {
    let build = Build::current();
    formats()
        .into_iter()
        .map(|format| format.support_with(&build))
        .collect()
}

impl Filter {
    /// The levels the codec accepts; none for [`Filter::None`].
    pub const fn levels(self) -> Option<Levels> {
        let (min, max, default, unit) = match self {
            Self::None => return None,
            Self::Gzip => (0, 9, 6, LevelUnit::Effort),
            Self::Bzip2 => (1, 9, 6, LevelUnit::Effort),
            Self::Bzip3 => (
                1,
                crate::codec::BZIP3_MAX_BLOCK_MIB,
                16,
                LevelUnit::BlockMib,
            ),
            Self::Xz => (0, 9, 6, LevelUnit::Effort),
            Self::Zstd => (0, 22, 3, LevelUnit::Effort),
        };
        Some(Levels {
            min,
            max,
            default,
            unit,
        })
    }

    /// The codec's name as the documentation and methods list give it.
    pub const fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Gzip => "gzip",
            Self::Bzip2 => "bzip2",
            Self::Bzip3 => "bzip3",
            Self::Xz => "xz",
            Self::Zstd => "zstd",
        }
    }
}

fn attributes(metadata: Metadata) -> Vec<Attribute> {
    use Attribute::*;
    match metadata {
        Metadata::TarRecords => vec![Mode, ModifiedTime, Owner, Symlinks, Hardlinks],
        Metadata::UnixBasics => vec![Mode, ModifiedTime, Symlinks],
        Metadata::StagedFilesAndDirectories => vec![Mode, ModifiedTime],
    }
}

impl Format {
    /// What the format can do in this build and on this machine. Looks for
    /// the helpers the format needs.
    pub fn support(self) -> Support {
        self.support_with(&Build::current())
    }

    /// What the format can do given `build`.
    pub fn support_with(self, build: &Build) -> Support {
        use Availability::*;
        let capabilities = self.capabilities();
        let libarchive = || {
            if build.libarchive {
                Available
            } else {
                Availability::not_in_build("libarchive")
            }
        };
        let (read, levels, methods, solid) = match self {
            Self::Tar(filter) => {
                let read = if filter == Filter::Bzip3 && !build.bzip3 {
                    Availability::not_in_build("experimental-bzip3")
                } else {
                    Available
                };
                let methods = match filter {
                    Filter::None => vec![],
                    filter => vec![filter.name().to_string()],
                };
                let solid = if filter == Filter::None {
                    Solid::Never
                } else {
                    Solid::Always
                };
                (read, filter.levels(), methods, solid)
            }
            Self::Zip => (
                libarchive(),
                Some(Levels {
                    min: 0,
                    max: 9,
                    default: 6,
                    unit: LevelUnit::Effort,
                }),
                vec!["deflate".into(), "store".into()],
                Solid::Never,
            ),
            Self::SevenZip => (
                libarchive(),
                Some(Levels {
                    min: 0,
                    max: 9,
                    default: 6,
                    unit: LevelUnit::Effort,
                }),
                vec!["lzma2".into()],
                Solid::Always,
            ),
            Self::Rar => (
                libarchive(),
                Some(Levels {
                    min: 0,
                    max: 5,
                    default: 3,
                    unit: LevelUnit::Effort,
                }),
                vec!["rar5".into()],
                Solid::Never,
            ),
        };
        let (create, helper) = match self {
            Self::Rar if !build.rar_create => (Availability::not_in_build("rar-create"), None),
            Self::Rar => match &build.rar {
                HelperState::Unknown => (Available, None),
                HelperState::Missing => (
                    HelperMissing {
                        helper: "rar".into(),
                    },
                    Some(Helper {
                        name: "rar".into(),
                        path: None,
                        version: None,
                    }),
                ),
                HelperState::Found(helper) => (Available, Some(helper.clone())),
            },
            _ => (read.clone(), None),
        };
        let (read_encrypted, write_encrypted, volumes) = match self {
            Self::Tar(_) => (
                Unsupported,
                Unsupported,
                Availability::not_implemented("FMT-1"),
            ),
            Self::Zip | Self::SevenZip | Self::Rar => (
                Availability::not_implemented("ENC-1"),
                Availability::not_implemented("ENC-2"),
                Availability::not_implemented("FMT-1"),
            ),
        };
        Support {
            format: self,
            convert: create.clone(),
            create,
            list: read.clone(),
            extract: read.clone(),
            test: read,
            edit: Availability::not_implemented("CRT-4"),
            read_encrypted,
            write_encrypted,
            volumes,
            levels,
            methods,
            solid,
            read_from: match capabilities.read {
                ReadAccess::Stream => ReadFrom::Stream,
                ReadAccess::SeekableFile => ReadFrom::SeekableFile,
            },
            write_to: match capabilities.write {
                WriteAccess::Stream => WriteTo::Stream,
                WriteAccess::BufferedStream => WriteTo::BufferedStream,
                WriteAccess::Staged { .. } => WriteTo::Staged,
            },
            read_metadata: attributes(capabilities.read_metadata),
            write_metadata: attributes(capabilities.write_metadata),
            helper,
        }
    }
}

/// An archive on disk and what can be done with it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArchiveSupport {
    /// The archive's format, from its contents.
    pub format: Format,
    /// Whether the archive is a regular file, which formats that need
    /// seeking require.
    pub seekable: bool,
    /// What can be done with it. A format that needs seeking, on a pipe, cannot
    /// be listed, extracted or tested.
    pub support: Support,
}

/// Identify the archive at `path` from its contents and say what can be
/// done with it. A format that needs a seekable file, read from a pipe,
/// cannot be listed, extracted or tested.
pub fn of_archive(path: &Path) -> Result<ArchiveSupport> {
    let seekable = path != Path::new("-")
        && fs::metadata(path)
            .with_context(|| format!("opening {}", path.display()))?
            .file_type()
            .is_file();
    let (prefix, _) = crate::probe(crate::open_input(path)?)?;
    if prefix.is_empty() {
        return Err(Error::new(ErrorKind::NotAnArchive, "empty archive input"));
    }
    let format = Format::detect(&prefix);
    // Only RAR needs a helper; skip running it for every other format.
    let build = if format == Format::Rar {
        Build::current()
    } else {
        Build::compiled()
    };
    let mut support = format.support_with(&build);
    if !seekable && support.read_from == ReadFrom::SeekableFile {
        for operation in [&mut support.list, &mut support.extract, &mut support.test] {
            *operation = Availability::Unsupported;
        }
    }
    Ok(ArchiveSupport {
        format,
        seekable,
        support,
    })
}

/// Look for RARLAB `rar` on `PATH` and ask its version.
fn find_rar() -> HelperState {
    let Some(path) = std::env::var_os("PATH") else {
        return HelperState::Missing;
    };
    let Some(program) = std::env::split_paths(&path)
        .map(|dir| dir.join("rar"))
        .find(|candidate| {
            fs::metadata(candidate).is_ok_and(|meta| {
                !meta.file_type().is_dir()
                    && !meta.file_type().is_fifo()
                    && meta.permissions().mode() & 0o111 != 0
            })
        })
    else {
        return HelperState::Missing;
    };
    // `rar` with no arguments prints "RAR 7.01   Copyright ..." first.
    let version = Command::new(&program)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .and_then(|output| {
            let text = String::from_utf8_lossy(&output.stdout).into_owned();
            let line = text
                .lines()
                .find(|line| !line.trim().is_empty())?
                .to_owned();
            let mut words = line.split_whitespace();
            (words.next()? == "RAR").then(|| words.next().map(str::to_owned))?
        });
    HelperState::Found(Helper {
        name: "rar".into(),
        path: Some(program),
        version,
    })
}

/// The format matrix in `docs/formats.md`, as Markdown, generated from
/// [`Build::full`].
pub fn markdown_matrix() -> String {
    let build = Build::full();
    let mut out = String::from(
        "| Format | Create | List, extract, test | Levels (default) | Methods | Solid | Reads from | Writes to | Stores |\n\
         | --- | --- | --- | --- | --- | --- | --- | --- | --- |\n",
    );
    for format in formats() {
        let support = format.support_with(&build);
        let levels = support.levels.map_or("—".to_string(), |levels| {
            let unit = match levels.unit {
                LevelUnit::Effort => "",
                LevelUnit::BlockMib => " MiB blocks",
            };
            format!("{}–{} ({}){unit}", levels.min, levels.max, levels.default)
        });
        let create = if format == Format::Rar {
            "With RARLAB `rar`".to_string()
        } else {
            describe(&support.create)
        };
        let feature = match format {
            Format::Tar(Filter::Bzip3) => " (experimental-bzip3)",
            Format::Zip | Format::SevenZip => " (libarchive)",
            Format::Rar => " (libarchive, rar-create)",
            _ => "",
        };
        let methods = if support.methods.is_empty() {
            "—".to_string()
        } else {
            support.methods.join(", ")
        };
        let stores = support
            .write_metadata
            .iter()
            .map(|attribute| attribute.label())
            .collect::<Vec<_>>()
            .join(", ");
        out.push_str(&format!(
            "| {}{feature} | {create} | {} | {levels} | {methods} | {} | {} | {} | {stores} |\n",
            name(format),
            describe(&support.list),
            support.solid.label(),
            support.read_from.label(),
            support.write_to.label(),
        ));
    }
    out
}

impl Solid {
    /// A short English label, as the format matrix shows it.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Never => "no",
            Self::Always => "yes",
        }
    }
}

impl ReadFrom {
    /// A short English label, as the format matrix shows it.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Stream => "any stream",
            Self::SeekableFile => "a seekable file",
        }
    }
}

impl WriteTo {
    /// A short English label, as the format matrix shows it.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Stream => "any stream",
            Self::BufferedStream => "any stream, buffered",
            Self::Staged => "any stream, staged",
        }
    }
}

impl Attribute {
    /// A short English label, as the format matrix shows it.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Mode => "mode",
            Self::ModifiedTime => "modified time",
            Self::Owner => "owner",
            Self::Symlinks => "symlinks",
            Self::Hardlinks => "hardlinks",
        }
    }
}

fn describe(availability: &Availability) -> String {
    match availability {
        Availability::Available => "Yes".into(),
        Availability::NotInBuild { feature } => format!("Not in this build ({feature})"),
        Availability::HelperMissing { helper } => format!("Needs `{helper}`"),
        Availability::NotImplemented { story } => format!("Not yet ({story})"),
        Availability::Unsupported => "No".into(),
    }
}

fn name(format: Format) -> &'static str {
    match format {
        Format::Tar(Filter::None) => "tar",
        Format::Tar(Filter::Gzip) => "tar.gz",
        Format::Tar(Filter::Bzip2) => "tar.bz2",
        Format::Tar(Filter::Bzip3) => "tar.bz3",
        Format::Tar(Filter::Xz) => "tar.xz",
        Format::Tar(Filter::Zstd) => "tar.zst",
        Format::Zip => "ZIP",
        Format::SevenZip => "7z",
        Format::Rar => "RAR",
    }
}
