//! Stable, goal-oriented compression profiles.
//!
//! This module deliberately has no dependency on the command-line layer.  A
//! caller can resolve a profile first and then pass the resulting format and
//! tuning values to an archive writer, or serialize [`ResolutionExplanation`]
//! for an `--explain` response.
//!
//! The profile promises are deliberately comparative rather than absolute:
//! `fast` favors lower elapsed time, `balanced` is the general-purpose
//! default, `small` favors a smaller result at a higher time/memory cost, and
//! `portable` favors broadly available readers and conservative metadata.
//! These are versioned contracts; changing a default requires a new schema
//! version rather than silently changing an existing profile.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Machine-readable version of the profile contract and explanation shape.
pub const PROFILE_SCHEMA_VERSION: &str = "xc.profile.v1";

/// Stable user-facing profile names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Profile {
    Fast,
    #[default]
    Balanced,
    Small,
    Portable,
}

impl Profile {
    /// Exercised by `tests/profile.rs`, which includes this file with
    /// `#[path]` rather than through a library target, so the binary build
    /// cannot see the use.
    #[allow(dead_code)]
    pub const ALL: [Self; 4] = [Self::Fast, Self::Balanced, Self::Small, Self::Portable];

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Balanced => "balanced",
            Self::Small => "small",
            Self::Portable => "portable",
        }
    }

    pub fn parse(value: &str) -> Result<Self, ProfileError> {
        match value {
            "fast" => Ok(Self::Fast),
            "balanced" => Ok(Self::Balanced),
            "small" => Ok(Self::Small),
            "portable" => Ok(Self::Portable),
            _ => Err(ProfileError::UnknownProfile(value.to_owned())),
        }
    }

    /// A user-facing promise, kept in data so help and JSON can use the same
    /// wording and so tests can pin the versioned contract.
    pub const fn promise(self) -> ProfilePromise {
        match self {
            Self::Fast => ProfilePromise {
                goal: "finish sooner",
                relative_time: "typically the quickest profile on ordinary inputs",
                expected_size: "accepts a larger result than small when time is prioritized",
                compatibility: "uses the widely supported tar.zst format by default",
                memory: "low-to-moderate working memory",
                metadata: "preserves the normal archive metadata policy",
            },
            Self::Balanced => ProfilePromise {
                goal: "make a sensible general-purpose archive",
                relative_time: "middle-of-the-road time expectation",
                expected_size: "middle-of-the-road size expectation",
                compatibility: "uses tar.zst by default",
                memory: "moderate working memory",
                metadata: "preserves the normal archive metadata policy",
            },
            Self::Small => ProfilePromise {
                goal: "use less storage",
                relative_time: "may take materially longer than balanced",
                expected_size: "aims for a smaller result on compressible inputs",
                compatibility: "uses tar.zst by default; choose another format when needed",
                memory: "higher working memory may be needed",
                metadata: "preserves the normal archive metadata policy",
            },
            Self::Portable => ProfilePromise {
                goal: "read the archive on more systems",
                relative_time: "conservative settings can take longer than fast",
                expected_size: "may be larger than small",
                compatibility: "uses tar.gz by default for broad reader availability",
                memory: "low working memory",
                metadata: "uses conservative metadata choices for cross-platform exchange",
            },
        }
    }
}

impl fmt::Display for Profile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProfilePromise {
    pub goal: &'static str,
    pub relative_time: &'static str,
    pub expected_size: &'static str,
    pub compatibility: &'static str,
    pub memory: &'static str,
    pub metadata: &'static str,
}

/// Formats understood by the profile layer.  The names match output suffixes
/// used by xc, while keeping this module independent of `src::format`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    #[serde(rename = "tar.zst")]
    TarZstd,
    #[serde(rename = "tar.gz")]
    TarGzip,
    #[serde(rename = "tar.xz")]
    TarXz,
    #[serde(rename = "tar.bz2")]
    TarBzip2,
    #[serde(rename = "tar")]
    Tar,
    #[serde(rename = "zst")]
    RawZstd,
    #[serde(rename = "gz")]
    RawGzip,
    #[serde(rename = "xz")]
    RawXz,
    #[serde(rename = "bz2")]
    RawBzip2,
    #[serde(rename = "lz4")]
    RawLz4,
    #[serde(rename = "raw")]
    Raw,
    #[serde(rename = "zip")]
    Zip,
    #[serde(rename = "7z")]
    SevenZ,
}

impl Format {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TarZstd => "tar.zst",
            Self::TarGzip => "tar.gz",
            Self::TarXz => "tar.xz",
            Self::TarBzip2 => "tar.bz2",
            Self::Tar => "tar",
            Self::RawZstd => "zst",
            Self::RawGzip => "gz",
            Self::RawXz => "xz",
            Self::RawBzip2 => "bz2",
            Self::RawLz4 => "lz4",
            Self::Raw => "raw",
            Self::Zip => "zip",
            Self::SevenZ => "7z",
        }
    }

    /// As `from_suffix`, but names the offending value in the error. Only
    /// `tests/profile.rs` calls it, via the `#[path]` include above.
    #[allow(dead_code)]
    pub fn parse(value: &str) -> Result<Self, ProfileError> {
        Self::from_suffix(value).ok_or_else(|| ProfileError::UnknownFormat(value.to_owned()))
    }

    pub fn from_suffix(value: &str) -> Option<Self> {
        let value = value
            .strip_prefix('.')
            .unwrap_or(value)
            .to_ascii_lowercase();
        Some(match value.as_str() {
            "tar.zst" | "tzst" => Self::TarZstd,
            "tar.gz" | "tgz" => Self::TarGzip,
            "tar.xz" | "txz" => Self::TarXz,
            "tar.bz2" | "tbz2" | "tbz" => Self::TarBzip2,
            "tar" => Self::Tar,
            "zst" => Self::RawZstd,
            "gz" => Self::RawGzip,
            "xz" => Self::RawXz,
            "bz2" => Self::RawBzip2,
            "lz4" => Self::RawLz4,
            "raw" => Self::Raw,
            // Comic-book archives are the same containers under another name.
            // Note this is a *second* suffix table of three:
            // `format::Format::from_path` and `main::profile_format_from_path`
            // are the others, and all three must agree or the two CLI surfaces
            // disagree about what a destination means. Recorded as S26.
            "zip" | "cbz" => Self::Zip,
            "7z" | "cb7" => Self::SevenZ,
            _ => return None,
        })
    }

    const fn codec(self) -> Codec {
        match self {
            Self::TarZstd | Self::RawZstd => Codec::Zstd,
            Self::TarGzip | Self::RawGzip => Codec::Gzip,
            Self::TarXz | Self::RawXz => Codec::Xz,
            Self::TarBzip2 | Self::RawBzip2 => Codec::Bzip2,
            Self::RawLz4 => Codec::Lz4,
            Self::Tar | Self::Raw | Self::Zip | Self::SevenZ => Codec::None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Codec {
    Zstd,
    Gzip,
    Xz,
    Bzip2,
    Lz4,
    None,
}

/// Inputs to the deterministic resolver. `output_suffix` is the suffix of an
/// explicit destination (for example `tar.gz` or `zip`), not a full path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ResolveRequest<'a> {
    pub profile: Profile,
    pub format: Option<Format>,
    pub output_suffix: Option<&'a str>,
    pub level: Option<i32>,
    /// Zero means the caller requested automatic worker selection. It remains
    /// zero in the result so the profile contract stays machine-independent.
    pub threads: Option<u32>,
}

/// Why a resolved value differs from a profile's base defaults.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Decision {
    pub field: &'static str,
    pub value: String,
    pub reason: String,
}

/// Stable, machine-readable explanation suitable for JSON output.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolutionExplanation {
    pub schema_version: &'static str,
    pub profile: Profile,
    pub promise: ProfilePromise,
    pub format: Format,
    pub level: Option<i32>,
    pub threads: u32,
    pub metadata_policy: MetadataPolicy,
    pub decisions: Vec<Decision>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MetadataPolicy {
    Normal,
    ConservativePortable,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedProfile {
    pub explanation: ResolutionExplanation,
}

impl ResolvedProfile {
    pub fn format(&self) -> Format {
        self.explanation.format
    }
    pub fn level(&self) -> Option<i32> {
        self.explanation.level
    }
    pub fn threads(&self) -> u32 {
        self.explanation.threads
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileError {
    UnknownProfile(String),
    UnknownFormat(String),
    ConflictingFormat {
        format: Format,
        suffix: String,
    },
    ImpossibleCombination {
        message: String,
        alternative: String,
    },
}

impl fmt::Display for ProfileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownProfile(value) => write!(
                f,
                "unknown profile '{value}'; use fast, balanced, small, or portable"
            ),
            Self::UnknownFormat(value) => write!(f, "unknown output format '{value}'"),
            Self::ConflictingFormat { format, suffix } => write!(
                f,
                "format '{}' conflicts with output suffix '{suffix}'",
                format.as_str()
            ),
            Self::ImpossibleCombination {
                message,
                alternative,
            } => write!(f, "{message}; {alternative}"),
        }
    }
}

impl std::error::Error for ProfileError {}

/// Resolve the profile deterministically. No host CPU count, filesystem state,
/// or wall-clock value is consulted.
pub fn resolve(request: ResolveRequest<'_>) -> Result<ResolvedProfile, ProfileError> {
    let format = match (request.format, request.output_suffix) {
        (Some(format), Some(suffix)) => {
            let suffix_format = Format::from_suffix(suffix)
                .ok_or_else(|| ProfileError::UnknownFormat(suffix.to_owned()))?;
            if format != suffix_format {
                return Err(ProfileError::ConflictingFormat {
                    format,
                    suffix: suffix.to_owned(),
                });
            }
            format
        }
        (Some(format), None) => format,
        (None, Some(suffix)) => Format::from_suffix(suffix)
            .ok_or_else(|| ProfileError::UnknownFormat(suffix.to_owned()))?,
        (None, None) => match request.profile {
            Profile::Portable => Format::TarGzip,
            _ => Format::TarZstd,
        },
    };

    if format.codec() == Codec::Lz4 {
        return Err(ProfileError::ImpossibleCombination {
            message: "lz4 is a read-only compatibility format".into(),
            alternative: "choose tar.zst, tar.gz, tar.xz, tar.bz2, zip, or 7z".into(),
        });
    }

    let base_level = match (request.profile, format.codec()) {
        (_, Codec::Zstd) => match request.profile {
            Profile::Fast => 1,
            Profile::Balanced => 11,
            Profile::Small => 19,
            Profile::Portable => 3,
        },
        (Profile::Fast, _) => 1,
        (Profile::Balanced, _) => 6,
        (Profile::Small, _) => 9,
        (Profile::Portable, _) => 6,
    };
    let level = match (request.level, format.codec()) {
        (Some(_), Codec::None) => {
            return Err(ProfileError::ImpossibleCombination {
                message: format!("format '{}' has no compression level", format.as_str()),
                alternative: "omit --level or choose a compressed format".into(),
            });
        }
        (Some(level), _) if !(0..=22).contains(&level) => {
            return Err(ProfileError::ImpossibleCombination {
                message: format!("compression level {level} is outside the supported range 0..=22"),
                alternative: "choose a level from 0 through 22".into(),
            });
        }
        (Some(level), _) => Some(level),
        (None, Codec::None) => None,
        (None, _) => Some(base_level),
    };

    let base_threads = match format.codec() {
        Codec::Zstd => match request.profile {
            Profile::Fast | Profile::Balanced => 0,
            Profile::Small | Profile::Portable => 1,
        },
        Codec::None => 1,
        Codec::Gzip | Codec::Xz | Codec::Bzip2 => 1,
        Codec::Lz4 => unreachable!(),
    };
    let threads = request.threads.unwrap_or(base_threads);
    // xz is multithreaded and always was: `liblzma`'s `MtStreamBuilder` is
    // wired up in `codec::xz`. This guard used to reject it alongside gzip and
    // bzip2, which meant `--threads 8 --format tar.xz` failed with a message
    // saying xz "supports one encoder thread" -- while `--threads 0` sailed
    // past the `> 1` test, resolved to every core, and produced a genuinely
    // multithreaded archive. The only reachable way to use the feature was the
    // one value the error implied was unavailable.
    if matches!(format.codec(), Codec::Gzip | Codec::Bzip2) && threads > 1 {
        return Err(ProfileError::ImpossibleCombination {
            message: format!("format '{}' supports one encoder thread", format.as_str()),
            alternative: "use --threads 1, or tar.xz / a zstd format for multiple threads".into(),
        });
    }

    let metadata_policy = if request.profile == Profile::Portable {
        MetadataPolicy::ConservativePortable
    } else {
        MetadataPolicy::Normal
    };
    let mut decisions = Vec::new();
    if request.format.is_some() || request.output_suffix.is_some() {
        decisions.push(Decision {
            field: "format",
            value: format.as_str().into(),
            reason: "explicit format or output suffix constrained the container and codec".into(),
        });
    }
    if let Some(level) = request.level {
        decisions.push(Decision {
            field: "level",
            value: level.to_string(),
            reason: "explicit level overrides the profile level".into(),
        });
    }
    if let Some(threads) = request.threads {
        decisions.push(Decision {
            field: "threads",
            value: threads.to_string(),
            reason: "explicit thread override wins; zero is preserved as automatic selection"
                .into(),
        });
    }
    if format
        != match request.profile {
            Profile::Portable => Format::TarGzip,
            _ => Format::TarZstd,
        }
    {
        decisions.push(Decision {
            field: "format",
            value: format.as_str().into(),
            reason: "selected format is compatible with the requested output constraint".into(),
        });
    }
    if metadata_policy == MetadataPolicy::ConservativePortable {
        decisions.push(Decision {
            field: "metadata_policy",
            value: "conservative_portable".into(),
            reason: "portable profile favors cross-platform metadata behavior".into(),
        });
    }

    Ok(ResolvedProfile {
        explanation: ResolutionExplanation {
            schema_version: PROFILE_SCHEMA_VERSION,
            profile: request.profile,
            promise: request.profile.promise(),
            format,
            level,
            threads,
            metadata_policy,
            decisions,
        },
    })
}
