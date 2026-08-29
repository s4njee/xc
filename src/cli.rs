use clap::{ArgAction, Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "xc",
    version,
    about = "A uniform front end for zstd, tar, and 7z",
    arg_required_else_help = true,
    subcommand_negates_reqs = true,
    args_conflicts_with_subcommands = true,
    after_help = "\
Examples:
  xc --zstd -19 -T0 folder file.tar.zst
  xc folder out.tar.zst
  xc -x backup.tar.zst ./restore
  xc -l backup.tar.zst
  xc --zstd -19 bigfile.bin bigfile.bin.zst
  xc bench --help

Compression level is -N (e.g. -19). Threads are -TN (e.g. -T0 for all cores).
A file named -19 is reachable as ./-19 or after --.
A single argument that looks like an archive is extracted into the current directory.
Benchmarking: measurement in Rust via `xc bench`, orchestration optional
(`scripts/bench.py` shells out to it).
"
)]
pub struct Cli {
    /// Create an archive (default)
    #[arg(short = 'c', long, group = "mode")]
    pub create: bool,

    /// Extract
    #[arg(short = 'x', long, group = "mode")]
    pub extract: bool,

    /// List entries, no writes
    #[arg(short = 'l', long, group = "mode")]
    pub list: bool,

    /// Decode fully, verify, discard output
    #[arg(short = 't', long, group = "mode")]
    pub test: bool,

    /// zstd codec
    #[arg(long, group = "codec")]
    pub zstd: bool,

    /// gzip codec
    #[arg(long, group = "codec")]
    pub gzip: bool,

    /// xz/LZMA2 codec
    #[arg(long, group = "codec")]
    pub xz: bool,

    /// 7z container
    #[arg(long = "7z", group = "codec")]
    pub seven_z: bool,

    /// tar with no compression
    #[arg(long, group = "codec")]
    pub tar: bool,

    /// Compression level
    #[arg(long, value_name = "N")]
    pub level: Option<u32>,

    /// Worker threads; 0 = one per logical core
    #[arg(long, default_value_t = 0, value_name = "N")]
    pub threads: u32,

    /// zstd long-distance matching (default window log 27 when bare)
    #[arg(
        long,
        require_equals = true,
        num_args = 0..=1,
        default_missing_value = "27",
        value_name = "N"
    )]
    pub long: Option<u32>,

    /// Unlock zstd levels 20–22
    #[arg(long)]
    pub ultra: bool,

    /// zstd negative levels
    #[arg(
        long,
        require_equals = true,
        num_args = 0..=1,
        default_missing_value = "1",
        value_name = "N"
    )]
    pub fast: Option<u32>,

    /// Overwrite existing destination
    #[arg(short, long)]
    pub force: bool,

    /// Keep sources (default; present for muscle memory)
    #[arg(short = 'k', long, conflicts_with = "remove")]
    pub keep: bool,

    /// Delete sources after a successful create (requires --force if not a TTY)
    #[arg(long, conflicts_with = "keep")]
    pub remove: bool,

    /// Per-entry logging; repeat for sizes
    #[arg(short, long, action = ArgAction::Count)]
    pub verbose: u8,

    /// Errors only, no progress bar
    #[arg(short, long)]
    pub quiet: bool,

    /// Exclude glob (repeatable)
    #[arg(long, value_name = "GLOB", action = ArgAction::Append)]
    pub exclude: Vec<String>,

    /// File of exclude globs, one per line
    #[arg(long, value_name = "FILE", action = ArgAction::Append)]
    pub exclude_from: Vec<PathBuf>,

    /// chdir before resolving sources
    #[arg(short = 'C', long, value_name = "DIR")]
    pub directory: Option<PathBuf>,

    /// Follow symlinks instead of storing them
    #[arg(long)]
    pub dereference: bool,

    /// Extract-side path stripping
    #[arg(long, value_name = "N", default_value_t = 0)]
    pub strip_components: u32,

    /// Print the plan (codec, level, threads, sources), write nothing
    #[arg(long)]
    pub dry_run: bool,

    /// I/O buffer size (e.g. 64k, 256k, 1M, 4M); overrides XC_BUF_SIZE (B23)
    #[arg(long, value_name = "BYTES")]
    pub buf_size: Option<String>,

    /// Show wall, user, sys CPU time and CPU efficiency (B1). Goes to stderr.
    #[arg(
        long,
        value_name = "MODE",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = ""
    )]
    pub stats: Option<String>,

    /// Create: SOURCE... DEST; extract: ARCHIVE [DIR]; list/test: ARCHIVE
    #[arg(value_name = "PATH")]
    pub paths: Vec<PathBuf>,

    #[command(subcommand)]
    pub command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Benchmark compression (measurement in Rust, orchestration optional)
    Bench(BenchCli),
}

#[derive(Debug, Parser, Clone)]
pub struct BenchCli {
    /// Sources to benchmark (file or directory)
    #[arg(
        required_unless_present = "corpus",
        conflicts_with = "corpus",
        value_name = "PATH"
    )]
    pub sources: Vec<PathBuf>,

    /// Generate a deterministic built-in corpus instead of reading PATH
    #[arg(long, value_enum, value_name = "NAME")]
    pub corpus: Option<CorpusProfile>,

    /// Seed for deterministic built-in corpus generation
    #[arg(long, default_value_t = 1_592_614_637, value_name = "N")]
    pub seed: u64,

    /// Override the built-in corpus logical size (e.g. 32M)
    #[arg(long, requires = "corpus", value_name = "BYTES")]
    pub corpus_size: Option<String>,

    /// Override the built-in corpus regular-file count
    #[arg(long, requires = "corpus", value_name = "N")]
    pub corpus_files: Option<u32>,

    /// Preserve the generated corpus and scratch directory
    #[arg(long, requires = "corpus")]
    pub keep_corpus: bool,

    /// zstd codec
    #[arg(long, group = "bench-codec")]
    pub zstd: bool,

    /// gzip codec
    #[arg(long, group = "bench-codec")]
    pub gzip: bool,

    /// xz/LZMA2 codec
    #[arg(long, group = "bench-codec")]
    pub xz: bool,

    /// 7z container
    #[arg(long = "7z", group = "bench-codec")]
    pub seven_z: bool,

    /// tar with no compression
    #[arg(long, group = "bench-codec")]
    pub tar: bool,

    /// Compression level
    #[arg(long, value_name = "N")]
    pub level: Option<u32>,

    /// Sweep levels: 1,3,9,19 or 1..19 or 1..19:2 (B6 cross product)
    #[arg(long, value_name = "LIST")]
    pub levels: Option<String>,

    /// Worker threads; 0 = one per logical core (single) or list for sweep: 1,2,4,0 (B6)
    #[arg(long, default_value = "0", value_name = "N|LIST")]
    pub threads: String,

    /// Sweep codecs: zstd,xz,gzip,7z,tar — full cross product (B6)
    #[arg(long, value_name = "LIST")]
    pub codecs: Option<String>,

    /// zstd long-distance matching (default window log 27 when bare)
    #[arg(
        long,
        require_equals = true,
        num_args = 0..=1,
        default_missing_value = "27",
        value_name = "N"
    )]
    pub long: Option<u32>,

    /// Unlock zstd levels 20–22
    #[arg(long)]
    pub ultra: bool,

    /// zstd negative levels
    #[arg(
        long,
        require_equals = true,
        num_args = 0..=1,
        default_missing_value = "1",
        value_name = "N"
    )]
    pub fast: Option<u32>,

    /// Compatibility alias for --format json
    #[arg(long, conflicts_with = "format")]
    pub json: bool,

    /// Result format
    #[arg(long, value_enum, default_value_t = BenchFormat::Table)]
    pub format: BenchFormat,

    /// Sort comparison rows by compression ratio, speed, or peak RSS
    #[arg(long, value_enum, default_value_t = BenchSort::Speed)]
    pub sort: BenchSort,

    /// Append results to a file instead of writing them to stdout
    #[arg(long, value_name = "FILE")]
    pub output: Option<PathBuf>,

    /// Keep scratch archive (do not delete temp dir)
    #[arg(long)]
    pub keep: bool,

    /// Follow symlinks instead of storing them
    #[arg(long)]
    pub dereference: bool,

    /// Exclude glob (repeatable)
    #[arg(long, value_name = "GLOB", action = ArgAction::Append)]
    pub exclude: Vec<String>,

    /// File of exclude globs, one per line
    #[arg(long, value_name = "FILE", action = ArgAction::Append)]
    pub exclude_from: Vec<PathBuf>,

    /// Number of measured reps (median is headline, B5)
    #[arg(long, default_value_t = 5)]
    pub reps: u32,

    /// Warmup runs excluded from statistics and labeled (B5)
    #[arg(long, default_value_t = 3)]
    pub warmup: u32,

    /// Time budget like 10s, 500ms, 2m — reduces reps and says so per row (B5)
    #[arg(long, value_name = "DUR")]
    pub time_budget: Option<String>,

    /// I/O buffer size (e.g. 64k, 1M); overrides XC_BUF_SIZE (B23)
    #[arg(long, value_name = "BYTES")]
    pub buf_size: Option<String>,

    /// Sweep buffer sizes: 64k,256k,1M,4M (B23)
    #[arg(long, value_name = "LIST")]
    pub buf_sizes: Option<String>,

    /// Discard output while counting bytes and checksumming the write stream
    #[arg(long, value_name = "SINK")]
    pub sink: Option<String>,

    /// Source mode: cold=no pre-read, warm=pre-read outside timing, memory=preload (512 MiB max)
    #[arg(long, value_name = "MODE", default_value = "warm")]
    pub source_mode: String,

    /// Benchmark compression, decompression, or both (both verifies the round trip)
    #[arg(long, value_enum, default_value_t = BenchDirection::Compress)]
    pub direction: BenchDirection,

    /// Show wall, user, sys CPU time and CPU efficiency (B1)
    #[arg(
        long,
        value_name = "MODE",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = ""
    )]
    pub stats: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum BenchDirection {
    Compress,
    Decompress,
    Both,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum CorpusProfile {
    ManySmall,
    FewLarge,
    Mixed,
    Incompressible,
    HighlyCompressible,
    SourceTree,
}

impl CorpusProfile {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ManySmall => "many-small",
            Self::FewLarge => "few-large",
            Self::Mixed => "mixed",
            Self::Incompressible => "incompressible",
            Self::HighlyCompressible => "highly-compressible",
            Self::SourceTree => "source-tree",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum BenchFormat {
    Table,
    Json,
    Csv,
    Markdown,
    Html,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum BenchSort {
    Ratio,
    Speed,
    Rss,
}

impl BenchCli {
    pub fn codec_flag(&self) -> Option<CodecFlag> {
        if self.zstd {
            Some(CodecFlag::Zstd)
        } else if self.gzip {
            Some(CodecFlag::Gzip)
        } else if self.xz {
            Some(CodecFlag::Xz)
        } else if self.seven_z {
            Some(CodecFlag::SevenZ)
        } else if self.tar {
            Some(CodecFlag::Tar)
        } else {
            None
        }
    }
}

impl Cli {
    pub fn codec_flag(&self) -> Option<CodecFlag> {
        if self.zstd {
            Some(CodecFlag::Zstd)
        } else if self.gzip {
            Some(CodecFlag::Gzip)
        } else if self.xz {
            Some(CodecFlag::Xz)
        } else if self.seven_z {
            Some(CodecFlag::SevenZ)
        } else if self.tar {
            Some(CodecFlag::Tar)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CodecFlag {
    Zstd,
    Gzip,
    Xz,
    SevenZ,
    Tar,
}
