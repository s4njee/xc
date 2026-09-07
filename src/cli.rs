use clap::{ArgAction, Args, Parser, Subcommand, ValueEnum};
use std::path::PathBuf;

#[derive(Debug, Parser)]
#[command(
    name = "xc",
    version,
    about = "Pack, inspect, check, and safely unpack archives",
    arg_required_else_help = true,
    subcommand_negates_reqs = true,
    args_conflicts_with_subcommands = true,
    after_help = "\
Core jobs:
  xc pack photos/                  pack with a safe derived destination
  xc list photos.tar.zst           see what is inside
  xc check photos.tar.zst          decode and validate without writing
  xc unpack photos.tar.zst         restore photos/ from its one top-level folder
  xc -x --member path ARCHIVE DIR  restore one selected member

Run `xc help examples` for copyable examples, profiles, and SSH streaming.
Advanced codec switches remain available: --zstd, --gzip, --xz, --bzip2,
--tar, --zip, --7z, --level, and --threads. A filename beginning with '-' is
reachable after `--`.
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

    /// bzip2 codec
    #[arg(long = "bzip2", alias = "bz2", group = "codec")]
    pub bzip2: bool,

    /// xz/LZMA2 codec
    #[arg(long, group = "codec")]
    pub xz: bool,

    /// 7z container
    #[arg(long = "7z", group = "codec")]
    pub seven_z: bool,

    /// ZIP container
    #[arg(long, group = "codec")]
    pub zip: bool,

    /// Read an archive password from a file (the final line ending is ignored)
    #[arg(long, value_name = "FILE", conflicts_with_all = ["password_env", "password_fd", "password_prompt"])]
    pub password_file: Option<PathBuf>,

    /// Read an archive password from an environment variable
    #[arg(long, value_name = "NAME", conflicts_with_all = ["password_file", "password_fd", "password_prompt"])]
    pub password_env: Option<String>,

    /// Read an archive password from an inherited file descriptor
    #[arg(long, value_name = "FD", conflicts_with_all = ["password_file", "password_env", "password_prompt"])]
    pub password_fd: Option<u32>,

    /// Prompt for an archive password without echoing it
    #[arg(long, conflicts_with_all = ["password_file", "password_env", "password_fd"])]
    pub password_prompt: bool,

    /// Explicit archive format, primarily for stdin where extension inference is unavailable
    #[arg(
        long,
        value_enum,
        conflicts_with_all = ["zstd", "gzip", "bzip2", "xz", "seven_z", "zip", "tar"]
    )]
    pub format: Option<ArchiveFormat>,

    /// tar with no compression
    #[arg(long, group = "codec")]
    pub tar: bool,

    /// Compression level
    #[arg(long, value_name = "N")]
    pub level: Option<u32>,

    /// Codec worker threads; 0 = one per logical core. Reading and framing
    /// sources stays single-threaded (see --explain)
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

    /// XZ extreme mode (like xz -e)
    #[arg(short = 'e', long)]
    pub extreme: bool,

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

    /// Keep existing extracted paths (the default)
    #[arg(long, group = "extract-conflict")]
    pub keep_existing: bool,

    /// Replace existing extracted files and links; never removes a non-empty directory
    #[arg(long, group = "extract-conflict")]
    pub overwrite: bool,

    /// Replace an extracted path only when the archive member is newer
    #[arg(long, group = "extract-conflict")]
    pub overwrite_if_newer: bool,

    /// Stop extraction at the first existing-path conflict
    #[arg(long, group = "extract-conflict")]
    pub fail_on_conflict: bool,

    /// Write directly into the extraction destination instead of staging first
    #[arg(long)]
    pub in_place: bool,

    /// Treat an extract destination as a raw-stream output file rather than a directory
    #[arg(long, hide = true)]
    pub raw_output_file: bool,

    /// How the extract destination was chosen. Set by `xc unpack` so the
    /// plan line, receipts, and dry-run documents can say so (U9); explicit
    /// when the user named the destination themselves.
    #[arg(long, hide = true, value_enum)]
    pub destination_rule: Option<DestinationRule>,

    /// The profile word for the plan line, and whether the pack destination
    /// was derived. Set by `xc pack` so the preflight can name both (U19);
    /// unset when the user named the destination themselves.
    #[arg(long, hide = true, value_name = "PROFILE")]
    pub pack_profile: Option<String>,

    /// The pack destination was derived (from the source name, or from the
    /// current directory for multi-source packs). Set by `xc pack` so the
    /// preflight can say so (U19).
    #[arg(long, hide = true)]
    pub pack_derived: bool,

    /// Restore metadata group: mode, times, ownership, xattrs, acls, security, or all (repeatable)
    #[arg(long, value_name = "GROUP", value_delimiter = ',', action = ArgAction::Append)]
    pub preserve: Vec<String>,

    /// Do not restore metadata group: mode, times, ownership, xattrs, acls, security, or all (repeatable)
    #[arg(long = "no-preserve", value_name = "GROUP", value_delimiter = ',', action = ArgAction::Append)]
    pub no_preserve: Vec<String>,

    /// Fail if extended metadata cannot be stored or restored
    #[arg(long)]
    pub strict_metadata: bool,

    /// Store extended attributes and ACLs from the sources. Off by default:
    /// probing costs a syscall per file and most trees carry none. `xc backup`
    /// enables it automatically, since a restore should be faithful
    #[arg(long)]
    pub xattrs: bool,

    /// Keep sources (default; present for muscle memory)
    #[arg(short = 'k', long, conflicts_with = "remove")]
    pub keep: bool,

    /// Delete sources after a successful create (requires --force if not a TTY)
    #[arg(long, conflicts_with = "keep")]
    pub remove: bool,

    /// Commit an archive with unreadable or changed sources omitted
    #[arg(long)]
    pub allow_partial: bool,

    /// Per-entry logging; repeat for sizes
    #[arg(short, long, action = ArgAction::Count)]
    pub verbose: u8,

    /// Progress display: auto, bar, plain, or off
    #[arg(long, value_enum, value_name = "MODE")]
    pub progress: Option<ProgressMode>,

    /// Show no progress display; alias for --progress off
    #[arg(long)]
    pub noprogress: bool,

    /// Errors only, no progress bar
    #[arg(short, long)]
    pub quiet: bool,

    /// Exclude glob (repeatable)
    #[arg(long, value_name = "GLOB", action = ArgAction::Append)]
    pub exclude: Vec<String>,

    /// Include archive members matching a glob (repeatable; list/test/extract)
    #[arg(long, value_name = "GLOB", action = ArgAction::Append)]
    pub include: Vec<String>,

    /// Require every --include glob to match at least one member (U11).
    /// Hidden: it carries `unpack --only`'s promise across the classic argv
    /// round trip. `--only` is a positive selection, so a pattern that
    /// matches nothing is a mistake, not an empty result.
    #[arg(long, hide = true)]
    pub require_match: bool,

    /// Keep OS junk (.DS_Store, ._*, __MACOSX/, Thumbs.db, desktop.ini,
    /// .Spotlight-V100, .Trashes); excluded by default when creating
    #[arg(long)]
    pub include_junk: bool,

    /// Drop OS junk instead of restoring it (extract only)
    #[arg(long)]
    pub no_junk: bool,

    /// Select an exact archive member (repeatable; list/test/extract)
    #[arg(long, value_name = "NAME", action = ArgAction::Append)]
    pub member: Vec<String>,

    /// Read exact archive member names from a file (repeatable)
    #[arg(long, value_name = "FILE", action = ArgAction::Append)]
    pub members_from: Vec<PathBuf>,

    /// Read create sources from a file (repeatable; use - for stdin)
    #[arg(long, value_name = "FILE", action = ArgAction::Append)]
    pub files_from: Vec<PathBuf>,

    /// Treat --files-from records as literal paths, including leading dashes
    #[arg(long)]
    pub verbatim_files_from: bool,

    /// Read --members-from or --files-from records as NUL-delimited
    #[arg(long)]
    pub null: bool,

    /// File of exclude globs, one per line
    #[arg(long, value_name = "FILE", action = ArgAction::Append)]
    pub exclude_from: Vec<PathBuf>,

    /// chdir before resolving sources
    #[arg(short = 'C', long, value_name = "DIR")]
    pub directory: Option<PathBuf>,

    /// Follow symlinks instead of storing them
    #[arg(long)]
    pub dereference: bool,

    /// How to handle symlinks and hard links the container cannot store
    /// (ZIP hard links, 7z links, ...): fail, skip, or dereference
    #[arg(long, value_enum, value_name = "MODE")]
    pub links: Option<LinksPolicy>,

    /// Extract-side path stripping
    #[arg(long, value_name = "N", default_value_t = 0)]
    pub strip_components: u32,

    /// Print the plan (codec, level, threads, sources), write nothing
    #[arg(long)]
    pub dry_run: bool,

    /// Emit stable versioned JSON: a dry-run plan, or a test verification result
    #[arg(long)]
    pub json: bool,

    /// I/O buffer size (e.g. 64k, 256k, 1M, 4M); overrides XC_BUF_SIZE (B23)
    #[arg(long, value_name = "BYTES")]
    pub buf_size: Option<String>,

    /// Split the completed archive into numbered parts (e.g. 700M, 4G)
    #[arg(long, value_name = "BYTES")]
    pub volume_size: Option<String>,

    /// Embed a versioned SHA-256 content and metadata manifest
    #[arg(long)]
    pub manifest: bool,

    /// Sign the embedded manifest with an unencrypted Minisign secret key
    #[arg(long, value_name = "FILE")]
    pub manifest_signing_key: Option<PathBuf>,

    /// Minisign public key used to verify an embedded manifest signature
    #[arg(long, value_name = "FILE")]
    pub manifest_public_key: Option<PathBuf>,

    /// Require a valid embedded Minisign signature when testing or extracting
    #[arg(long)]
    pub require_signature: bool,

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
    /// Pack SOURCE... into a tar.zst archive
    #[command(
        long_about = "Pack SOURCE... into a tar.zst archive.\n\nExamples:\n  xc pack photos/\n  xc pack photos/ backup.tar.zst\n  xc pack photos/ notes/ --output backup.tar.zst"
    )]
    Pack(PackCli),
    /// Unpack an archive; a single top-level folder is restored as itself
    #[command(
        long_about = "Unpack an archive.\n\nExamples:\n  xc unpack photos.tar.zst\n  xc unpack photos.tar.zst --here"
    )]
    Unpack(UnpackCli),
    /// Check an archive without writing files
    #[command(
        after_help = "Examples:\n  xc check photos.tar.zst\n  xc check photos.tar.zst --json"
    )]
    Check(CheckCli),
    /// Print one archive member to stdout
    #[command(after_help = "Examples:\n  xc cat photos.tar.zst photos/config.yml")]
    Cat(CatCli),
    /// Benchmark compression (measurement in Rust, orchestration optional)
    Bench(BenchCli),
    /// Inspect archive contents and metadata without extracting
    #[command(after_help = "Examples:\n  xc info photos.tar.zst\n  xc info --json photos.tar.zst")]
    Info(InfoCli),
    /// List archive members in names, long, or JSON form
    #[command(
        after_help = "Examples:\n  xc list photos.tar.zst\n  xc list photos.tar.zst --format long"
    )]
    List(ListCli),
    /// Create and manage named backup records
    Backup(BackupCli),
    /// Restore a named backup record
    Restore(RestoreCli),
}

#[derive(Debug, Args, Clone)]
pub struct PackCli {
    /// Files or directories to archive; a final archive-suffixed path is the destination
    #[arg(value_name = "SOURCE")]
    pub sources: Vec<PathBuf>,

    /// Archive destination; use this for a name without a recognized archive suffix
    #[arg(long, value_name = "PATH")]
    pub output: Option<PathBuf>,

    /// Goal-oriented compression choice: fast, balanced, small, or portable
    #[arg(long, default_value = "balanced", value_name = "PROFILE")]
    pub profile: String,

    /// Explicit archive format; otherwise the output suffix or profile selects it
    #[arg(long, value_enum)]
    pub format: Option<ArchiveFormat>,

    /// Explain the resolved profile, format, level, threads, and metadata policy
    #[arg(long)]
    pub explain: bool,

    /// Permit replacing an existing explicit output archive
    #[arg(short, long)]
    pub force: bool,

    /// Compression level
    #[arg(long, value_name = "N")]
    pub level: Option<u32>,

    /// Codec worker threads; 0 = one per logical core. Reading and framing
    /// sources stays single-threaded (see --explain)
    #[arg(long, value_name = "N")]
    pub threads: Option<u32>,

    /// Store extended attributes and ACLs from the sources (off by default;
    /// `xc backup` always stores them)
    #[arg(long)]
    pub xattrs: bool,

    /// Exclude glob (repeatable)
    #[arg(long, value_name = "GLOB", action = ArgAction::Append)]
    pub exclude: Vec<String>,

    /// File of exclude globs, one per line
    #[arg(long, value_name = "FILE", action = ArgAction::Append)]
    pub exclude_from: Vec<PathBuf>,

    /// Read create sources from a file (repeatable; use - for stdin)
    #[arg(long, value_name = "FILE", action = ArgAction::Append)]
    pub files_from: Vec<PathBuf>,

    /// Treat --files-from records as literal paths, including leading dashes
    #[arg(long)]
    pub verbatim_files_from: bool,

    /// Read --files-from records as NUL-delimited
    #[arg(long)]
    pub null: bool,

    /// chdir before resolving sources
    #[arg(short = 'C', long, value_name = "DIR")]
    pub directory: Option<PathBuf>,

    /// Keep OS junk (.DS_Store, ._*, __MACOSX/, Thumbs.db, desktop.ini,
    /// .Spotlight-V100, .Trashes); excluded by default
    #[arg(long)]
    pub include_junk: bool,

    /// Show wall, user, sys CPU time and CPU efficiency. Goes to stderr
    #[arg(
        long,
        value_name = "MODE",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = ""
    )]
    pub stats: Option<String>,

    /// Delete sources after a successful create (requires --force if not a TTY).
    /// `--keep` lives only on the classic surface, so there is no sibling
    /// flag to conflict with here; naming one trips clap's debug asserts
    /// and `xc pack --help` panics in debug builds.
    #[arg(long)]
    pub remove: bool,

    /// Print the inferred plan without writing
    #[arg(long)]
    pub dry_run: bool,

    /// Progress display: auto, bar, plain, or off
    #[arg(long, value_enum, value_name = "MODE")]
    pub progress: Option<ProgressMode>,

    /// Show no progress display; alias for --progress off
    #[arg(long)]
    pub noprogress: bool,

    /// Errors only, no progress bar
    #[arg(short, long)]
    pub quiet: bool,

    /// Per-entry logging; repeat for sizes
    #[arg(short, long, action = ArgAction::Count)]
    pub verbose: u8,
}

#[derive(Debug, Args, Clone)]
pub struct UnpackCli {
    /// Archive to unpack
    #[arg(value_name = "ARCHIVE", required = true)]
    pub archive: PathBuf,

    /// Restore destination; defaults to the archive's single top-level
    /// folder, or an isolated directory beside ARCHIVE otherwise
    #[arg(long, value_name = "DIR", conflicts_with = "here")]
    pub output: Option<PathBuf>,

    /// Restore only these members: exact names (`photos/config.yml`) or
    /// include globs (`photos/*.yml`); a missing exact name fails before
    /// any write
    #[arg(long, value_name = "PATH", action = ArgAction::Append)]
    pub only: Vec<String>,

    /// Drop OS junk (.DS_Store, ._*, __MACOSX/, Thumbs.db, desktop.ini,
    /// .Spotlight-V100, .Trashes) instead of restoring it; the count is
    /// reported as skipped
    #[arg(long)]
    pub no_junk: bool,

    /// Restore into the current directory
    #[arg(long, conflicts_with = "output")]
    pub here: bool,

    /// Extract-side path stripping
    #[arg(long, value_name = "N", default_value_t = 0)]
    pub strip_components: u32,

    /// Keep existing extracted paths (the default)
    #[arg(long, group = "unpack-conflict")]
    pub keep_existing: bool,

    /// Replace existing extracted files and links; never removes a non-empty directory
    #[arg(long, group = "unpack-conflict")]
    pub overwrite: bool,

    /// Replace an extracted path only when the archive member is newer
    #[arg(long, group = "unpack-conflict")]
    pub overwrite_if_newer: bool,

    /// Stop extraction at the first existing-path conflict
    #[arg(long, group = "unpack-conflict")]
    pub fail_on_conflict: bool,

    /// Write directly into the extraction destination instead of staging first
    #[arg(long)]
    pub in_place: bool,

    /// Restore metadata group: mode, times, ownership, xattrs, acls, security, or all (repeatable)
    #[arg(long, value_name = "GROUP", value_delimiter = ',', action = ArgAction::Append)]
    pub preserve: Vec<String>,

    /// Do not restore metadata group: mode, times, ownership, xattrs, acls, security, or all (repeatable)
    #[arg(long = "no-preserve", value_name = "GROUP", value_delimiter = ',', action = ArgAction::Append)]
    pub no_preserve: Vec<String>,

    /// Fail if extended metadata cannot be stored or restored
    #[arg(long)]
    pub strict_metadata: bool,

    /// Print the inferred plan without writing
    #[arg(long)]
    pub dry_run: bool,

    /// Emit the dry-run plan as versioned JSON
    #[arg(long)]
    pub json: bool,

    /// Progress display: auto, bar, plain, or off
    #[arg(long, value_enum, value_name = "MODE")]
    pub progress: Option<ProgressMode>,

    /// Show no progress display; alias for --progress off
    #[arg(long)]
    pub noprogress: bool,

    /// Errors only, no progress bar
    #[arg(short, long)]
    pub quiet: bool,
}

#[derive(Debug, Args, Clone)]
pub struct CatCli {
    /// Archive to read a member from
    #[arg(value_name = "ARCHIVE", required = true)]
    pub archive: PathBuf,

    /// Member name(s); exactly one file member is printed
    #[arg(value_name = "MEMBER")]
    pub members: Vec<PathBuf>,
}

#[derive(Debug, Args, Clone)]
pub struct CheckCli {
    /// Archive to decode and validate
    #[arg(value_name = "ARCHIVE", required = true)]
    pub archive: PathBuf,

    /// Emit the stable verification result as JSON
    #[arg(long)]
    pub json: bool,

    /// Progress display: auto, bar, plain, or off
    #[arg(long, value_enum, value_name = "MODE")]
    pub progress: Option<ProgressMode>,

    /// Show no progress display; alias for --progress off
    #[arg(long)]
    pub noprogress: bool,

    /// Errors only, no progress bar
    #[arg(short, long)]
    pub quiet: bool,
}

#[derive(Debug, Parser, Clone)]
pub struct BackupCli {
    /// Create a backup from SOURCE... into DEST; with a subcommand, manage DEST
    #[arg(value_name = "PATH")]
    pub paths: Vec<PathBuf>,

    /// Human-readable label stored in the backup descriptor
    #[arg(long)]
    pub label: Option<String>,

    /// Archive format for the record (defaults to tar.zst)
    #[arg(long, value_enum, default_value = "tar.zst")]
    pub format: ArchiveFormat,

    /// Compression level passed to the archive writer
    #[arg(long, value_name = "N")]
    pub level: Option<u32>,

    /// Worker threads passed to the archive writer
    #[arg(long, default_value_t = 0, value_name = "N")]
    pub threads: u32,

    /// Read an archive password from a file without storing it in the descriptor
    #[arg(long, value_name = "FILE", conflicts_with_all = ["password_env", "password_fd", "password_prompt"])]
    pub password_file: Option<PathBuf>,

    /// Read an archive password from an environment variable
    #[arg(long, value_name = "NAME", conflicts_with_all = ["password_file", "password_fd", "password_prompt"])]
    pub password_env: Option<String>,

    /// Read an archive password from an inherited file descriptor
    #[arg(long, value_name = "FD", conflicts_with_all = ["password_file", "password_env", "password_prompt"])]
    pub password_fd: Option<u32>,

    /// Prompt for an archive password without echoing it
    #[arg(long, conflicts_with_all = ["password_file", "password_env", "password_fd"])]
    pub password_prompt: bool,

    /// Sign the embedded manifest with an unencrypted Minisign secret key
    #[arg(long, value_name = "FILE")]
    pub manifest_signing_key: Option<PathBuf>,

    /// Exclude matching source paths
    #[arg(long, value_name = "GLOB", action = ArgAction::Append)]
    pub exclude: Vec<String>,

    /// Read exclude globs from a file
    #[arg(long, value_name = "FILE", action = ArgAction::Append)]
    pub exclude_from: Vec<PathBuf>,

    /// Capture policy: auto falls back to live filesystems, required refuses fallback
    #[arg(long, value_enum, default_value = "off")]
    pub snapshot: SnapshotMode,

    /// Execute a pre-hook as a JSON argv array, for example ["sqlite3","db",".backup"]
    #[arg(long = "pre-hook", value_name = "JSON_ARGV", action = ArgAction::Append)]
    pub pre_hook: Vec<String>,

    /// Execute a post-hook as a JSON argv array without invoking a shell
    #[arg(long = "post-hook", value_name = "JSON_ARGV", action = ArgAction::Append)]
    pub post_hook: Vec<String>,

    /// Explicitly permit hooks to mutate live source trees
    #[arg(long)]
    pub allow_hook_mutation: bool,

    /// Validate the sources and record plan without creating a backup
    #[arg(long)]
    pub dry_run: bool,

    /// Emit the versioned descriptor or dry-run schema as JSON
    #[arg(long)]
    pub json: bool,

    /// Use a verified backup descriptor as the parent of an incremental record
    #[arg(long, value_name = "BASE", conflicts_with = "full")]
    pub incremental: Option<PathBuf>,

    /// Force a complete archive even when a backup workflow normally selects a delta
    #[arg(long)]
    pub full: bool,

    #[command(subcommand)]
    pub command: Option<BackupCommand>,
}

#[derive(Debug, Subcommand, Clone)]
pub enum BackupCommand {
    /// Remove old backup records from a backup root
    Prune(BackupPruneCli),
    /// List validated backup records
    List(BackupListCli),
    /// Find members across validated backup records
    Find(BackupFindCli),
    /// Verify a backup record and its dependencies
    Verify(BackupVerifyCli),
    /// Restore a backup into an isolated temporary destination and compare it
    Drill(BackupDrillCli),
    /// Transfer a complete backup record to an explicit file:// or ssh:// store
    Push(BackupPushCli),
    /// Compare local and remote backup inventories without deleting either side
    Reconcile(BackupReconcileCli),
    /// Import a validated backup chain into an explicit content-addressed store
    Store(BackupStoreCli),
    /// Garbage-collect unreferenced objects from a content-addressed store
    StoreGc(BackupStoreGcCli),
    /// Transactionally migrate a content-addressed store to a new store root
    StoreMigrate(BackupStoreMigrateCli),
    /// Restore a record from a content-addressed store after validating objects
    StoreRestore(BackupStoreRestoreCli),
    /// Compact referenced objects into a verified content-addressed pack
    StoreCompact(BackupStoreCompactCli),
}

#[derive(Debug, Args, Clone)]
pub struct BackupPruneCli {
    #[arg(value_name = "ROOT")]
    pub root: PathBuf,
    #[arg(long, value_name = "N")]
    pub keep_last: Option<usize>,
    #[arg(long, value_name = "N")]
    pub daily: Option<usize>,
    #[arg(long, value_name = "N")]
    pub weekly: Option<usize>,
    #[arg(long, value_name = "N")]
    pub monthly: Option<usize>,
    #[arg(long, value_name = "SECONDS")]
    pub older_than: Option<i64>,
    #[arg(long, value_name = "LABEL")]
    pub label: Option<String>,
    #[arg(long)]
    pub dry_run: bool,
    #[arg(long)]
    pub json: bool,
    #[arg(long)]
    pub break_lock: bool,
}

#[derive(Debug, Args, Clone)]
pub struct BackupListCli {
    #[arg(value_name = "ROOT")]
    pub root: PathBuf,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args, Clone)]
pub struct BackupFindCli {
    #[arg(value_name = "ROOT")]
    pub root: PathBuf,
    #[arg(value_name = "PATH")]
    pub path: PathBuf,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args, Clone)]
pub struct BackupVerifyCli {
    #[arg(value_name = "BACKUP")]
    pub backup: PathBuf,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args, Clone)]
pub struct BackupDrillCli {
    #[arg(value_name = "BACKUP")]
    pub backup: PathBuf,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args, Clone)]
pub struct BackupPushCli {
    #[arg(value_name = "BACKUP")]
    pub backup: PathBuf,
    #[arg(value_name = "DESTINATION")]
    pub destination: String,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args, Clone)]
pub struct BackupReconcileCli {
    #[arg(value_name = "LOCAL_ROOT")]
    pub local_root: PathBuf,
    #[arg(value_name = "DESTINATION")]
    pub destination: String,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args, Clone)]
pub struct BackupStoreCli {
    #[arg(value_name = "BACKUP")]
    pub backup: PathBuf,
    #[arg(value_name = "STORE_ROOT")]
    pub store_root: PathBuf,
    /// Fixed chunk size in bytes; the value is part of the store format
    #[arg(long, default_value_t = 4 * 1024 * 1024, value_name = "BYTES")]
    pub chunk_size: u64,
    /// Read an optional 32-byte-or-arbitrary secret used for AES-256-GCM objects
    #[arg(long, value_name = "FILE")]
    pub key_file: Option<PathBuf>,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args, Clone)]
pub struct BackupStoreGcCli {
    #[arg(value_name = "STORE_ROOT")]
    pub store_root: PathBuf,
    #[arg(long)]
    pub dry_run: bool,
    #[arg(long)]
    pub json: bool,
    #[arg(long, value_name = "FILE")]
    pub key_file: Option<PathBuf>,
}

#[derive(Debug, Args, Clone)]
pub struct BackupStoreMigrateCli {
    #[arg(value_name = "SOURCE_STORE")]
    pub source_store: PathBuf,
    #[arg(value_name = "DEST_STORE")]
    pub dest_store: PathBuf,
    /// Rechunk while migrating; omitted means preserve the source chunking
    #[arg(long, value_name = "BYTES")]
    pub chunk_size: Option<u64>,
    #[arg(long, value_name = "FILE")]
    pub source_key_file: Option<PathBuf>,
    #[arg(long, value_name = "FILE")]
    pub key_file: Option<PathBuf>,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args, Clone)]
pub struct BackupStoreRestoreCli {
    #[arg(value_name = "STORE_RECORD")]
    pub record: PathBuf,
    #[arg(value_name = "STORE_ROOT")]
    pub store_root: PathBuf,
    #[arg(value_name = "DEST_DIR")]
    pub dest_dir: Option<PathBuf>,
    #[arg(long)]
    pub require_verified: bool,
    #[arg(long)]
    pub preview: bool,
    #[arg(long = "map", value_name = "ROOT=DEST", action = ArgAction::Append)]
    pub map: Vec<String>,
    #[arg(long)]
    pub json: bool,
    #[arg(long, value_name = "FILE")]
    pub key_file: Option<PathBuf>,
}

#[derive(Debug, Args, Clone)]
pub struct BackupStoreCompactCli {
    #[arg(value_name = "STORE_ROOT")]
    pub store_root: PathBuf,
    #[arg(long, value_name = "FILE")]
    pub key_file: Option<PathBuf>,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Parser, Clone)]
pub struct RestoreCli {
    /// Backup record directory or descriptor path
    #[arg(value_name = "BACKUP")]
    pub backup: PathBuf,

    /// Destination directory
    #[arg(value_name = "DEST_DIR")]
    pub dest_dir: Option<PathBuf>,

    /// Require the backup descriptor and archive manifest to verify first
    #[arg(long)]
    pub require_verified: bool,

    /// Show the resolved restore chain, targets, and conflicts without writing
    #[arg(long)]
    pub preview: bool,

    /// Remap an archived source root, for example source=restored-source
    #[arg(long = "map", value_name = "ROOT=DEST", action = ArgAction::Append)]
    pub map: Vec<String>,

    /// Emit the versioned restore result
    #[arg(long)]
    pub json: bool,
}

/// How progress is rendered. `auto` is the default and picks by context; the
/// rest are for pinning it — CI logs, screen readers, and scripts that parse
/// stderr.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ProgressMode {
    /// A bar on a terminal, one line per step when stderr is redirected
    Auto,
    /// Always the live bar, even when stderr is not a terminal
    Bar,
    /// One line per step; no redraws, no control characters
    Plain,
    /// Nothing
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SnapshotMode {
    Auto,
    Required,
    Off,
}

/// Why an extract destination is what it is (U9).
///
/// `Explicit` is a path the user typed (`--output`, `--here`, or a classic
/// positional). `Isolated` is the stem-derived directory of today.
/// `SingleTopDir` is the aunpack rule: the archive held exactly one
/// top-level folder, so that folder became the destination.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum DestinationRule {
    Explicit,
    Isolated,
    SingleTopDir,
}

impl DestinationRule {
    pub fn as_str(self) -> &'static str {
        match self {
            DestinationRule::Explicit => "explicit",
            DestinationRule::Isolated => "isolated",
            DestinationRule::SingleTopDir => "single-top-dir",
        }
    }
}

#[derive(Debug, Args, Clone)]
pub struct InfoCli {
    /// Archive path, or - for stdin
    #[arg(value_name = "ARCHIVE")]
    pub archive: PathBuf,

    /// Explicit archive format for stdin or extensionless input
    #[arg(long, value_enum)]
    pub format: Option<ArchiveFormat>,

    /// Emit the versioned machine-readable schema
    #[arg(long)]
    pub json: bool,

    /// Progress display: auto, bar, plain, or off
    #[arg(long, value_enum, value_name = "MODE")]
    pub progress: Option<ProgressMode>,

    /// Show no progress display; alias for --progress off
    #[arg(long)]
    pub noprogress: bool,
}

#[derive(Debug, Parser, Clone)]
pub struct ListCli {
    /// Archive path
    #[arg(value_name = "ARCHIVE")]
    pub archive: PathBuf,

    /// Output format (names, tsv, json; `long` means tsv, deprecated)
    #[arg(long, value_enum)]
    pub format: Option<ListOutputFormat>,

    /// Human-readable long listing: modes, sizes, dates, link targets
    #[arg(long, short = 'l')]
    pub long: bool,

    /// Tree view with per-directory totals
    #[arg(long)]
    pub tree: bool,

    /// Limit the tree to N levels of depth (1 is top-level only)
    #[arg(long, value_name = "N", requires = "tree")]
    pub depth: Option<usize>,

    /// Explicit archive format for stdin or extensionless input
    #[arg(long, value_enum)]
    pub archive_format: Option<ArchiveFormat>,

    /// Progress display: auto, bar, plain, or off
    #[arg(long, value_enum, value_name = "MODE")]
    pub progress: Option<ProgressMode>,

    /// Show no progress display; alias for --progress off
    #[arg(long)]
    pub noprogress: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ListOutputFormat {
    Names,
    /// Tab-separated values (machine-readable).
    Tsv,
    /// Deprecated alias for `tsv`; warns, then behaves identically.
    Long,
    Json,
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

    /// bzip2 codec
    #[arg(long = "bzip2", alias = "bz2", group = "bench-codec")]
    pub bzip2: bool,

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

    /// Compare external binaries: zstd,tar+zstd,7zz,xz
    #[arg(long, value_name = "LIST")]
    pub compare: Option<String>,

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

    /// XZ extreme mode (like xz -e)
    #[arg(short = 'e', long)]
    pub extreme: bool,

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

    /// Disable the automatic first/last control arms for a quick sweep (B26)
    #[arg(long)]
    pub no_bracket: bool,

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
pub enum LinksPolicy {
    /// Refuse to create an archive when a link cannot be stored (default)
    Fail,
    /// Omit links the format cannot store
    Skip,
    /// Store the target content in place of the link
    Dereference,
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
        } else if self.bzip2 {
            Some(CodecFlag::Bzip2)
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
        } else if self.bzip2 {
            Some(CodecFlag::Bzip2)
        } else if self.xz {
            Some(CodecFlag::Xz)
        } else if self.seven_z {
            Some(CodecFlag::SevenZ)
        } else if self.zip {
            None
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
    Bzip2,
    Xz,
    SevenZ,
    Tar,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ArchiveFormat {
    Tar,
    #[value(name = "tar.zst")]
    TarZstd,
    #[value(name = "tar.gz")]
    TarGzip,
    #[value(name = "tar.xz")]
    TarXz,
    #[value(name = "tar.bz2", alias = "tbz2", alias = "tbz")]
    TarBzip2,
    #[value(name = "tar.lz4", alias = "tlz4")]
    TarLz4,
    Zstd,
    Gzip,
    #[value(name = "bz2", alias = "bzip2")]
    Bzip2,
    #[value(name = "lz4")]
    Lz4,
    Xz,
    #[value(name = "7z")]
    SevenZ,
    Zip,
}

impl ArchiveFormat {
    pub fn format(self) -> (crate::format::Container, crate::format::Codec) {
        use crate::format::{Codec, Container};
        match self {
            Self::Tar => (Container::Tar, Codec::None),
            Self::TarZstd => (Container::Tar, Codec::Zstd),
            Self::TarGzip => (Container::Tar, Codec::Gzip),
            Self::TarXz => (Container::Tar, Codec::Xz),
            Self::TarBzip2 => (Container::Tar, Codec::Bzip2),
            Self::TarLz4 => (Container::Tar, Codec::Lz4),
            Self::Zstd => (Container::Raw, Codec::Zstd),
            Self::Gzip => (Container::Raw, Codec::Gzip),
            Self::Bzip2 => (Container::Raw, Codec::Bzip2),
            Self::Lz4 => (Container::Raw, Codec::Lz4),
            Self::Xz => (Container::Raw, Codec::Xz),
            Self::SevenZ => (Container::SevenZ, Codec::None),
            Self::Zip => (Container::Zip, Codec::None),
        }
    }
}
