use crate::cli::{ArchiveFormat, Cli, CodecFlag, LinksPolicy};
use crate::error::Error;
use crate::format::{Codec, Container, Format};
use crate::selection::Selection;
use crate::source;
use std::collections::HashMap;
use std::ffi::OsString;
use std::fmt;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Create,
    Extract,
    List,
    Test,
}

impl fmt::Display for Mode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Mode::Create => "create",
            Mode::Extract => "extract",
            Mode::List => "list",
            Mode::Test => "test",
        })
    }
}

#[derive(Debug, Clone)]
pub enum Kind {
    Create {
        sources: Vec<PathBuf>,
        dest: PathBuf,
    },
    Extract {
        archive: PathBuf,
        dest_dir: PathBuf,
    },
    List {
        archive: PathBuf,
    },
    Test {
        archive: PathBuf,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sink {
    File,
    Null,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceMode {
    Cold,
    Warm,
    Memory,
}

/// What extraction does when an archive member already has a destination path.
///
/// This is deliberately separate from `--force`: force controls replacing the
/// archive output during create (and remains the compatibility spelling for a
/// raw-stream output file), while tree extraction has an explicit policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictPolicy {
    KeepExisting,
    Overwrite,
    OverwriteIfNewer,
    FailOnConflict,
}

/// Portable extraction metadata defaults. `times` means modification time:
/// atime and birth time are neither portable archive fields nor restored.
/// `security` labels (SELinux, capabilities, trusted.*) stay opt-in even when
/// `all` is requested.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MetadataPolicy {
    pub mode: bool,
    pub times: bool,
    /// Ownership is intentionally opt-in and strict: requesting it asks the
    /// platform to apply archive uid/gid and any failure aborts extraction.
    pub ownership: bool,
    pub xattrs: bool,
    pub acls: bool,
    pub security: bool,
}

impl Default for MetadataPolicy {
    fn default() -> Self {
        Self {
            mode: true,
            times: true,
            ownership: false,
            xattrs: true,
            acls: true,
            security: false,
        }
    }
}

impl MetadataPolicy {
    fn from_flags(preserve: &[String], no_preserve: &[String]) -> Result<Self, Error> {
        let mut policy = Self::default();
        for group in preserve {
            policy.set(group, true)?;
        }
        // Explicit denial wins if a group appears in both lists.
        for group in no_preserve {
            policy.set(group, false)?;
        }
        Ok(policy)
    }

    fn set(&mut self, group: &str, value: bool) -> Result<(), Error> {
        match group {
            "mode" => self.mode = value,
            "times" => self.times = value,
            "ownership" => self.ownership = value,
            "xattrs" => self.xattrs = value,
            "acls" => self.acls = value,
            "security" => self.security = value,
            "all" => {
                self.mode = value;
                self.times = value;
                self.ownership = value;
                self.xattrs = value;
                self.acls = value;
                if !value {
                    self.security = false;
                }
            }
            _ => {
                return Err(Error::usage(format!(
                    "unknown metadata group '{group}'; use mode,times,ownership,xattrs,acls,security,all"
                )));
            }
        }
        Ok(())
    }
}

impl ConflictPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::KeepExisting => "keep-existing",
            Self::Overwrite => "overwrite",
            Self::OverwriteIfNewer => "overwrite-if-newer",
            Self::FailOnConflict => "fail-on-conflict",
        }
    }
}

impl Sink {
    pub fn as_str(&self) -> &'static str {
        match self {
            Sink::File => "file",
            Sink::Null => "null",
        }
    }
}

impl SourceMode {
    pub fn as_str(&self) -> &'static str {
        match self {
            SourceMode::Cold => "cold",
            SourceMode::Warm => "warm",
            SourceMode::Memory => "memory",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Job {
    pub mode: Mode,
    pub kind: Kind,
    pub container: Container,
    pub codec: Codec,
    pub level: i32,
    pub threads: u32,
    pub threads_requested: u32,
    pub long: Option<u32>,
    pub ultra: bool,
    pub extreme: bool,
    pub force: bool,
    pub conflict_policy: ConflictPolicy,
    pub in_place: bool,
    pub raw_output_file: bool,
    /// Why the extract destination is what it is. Explicit unless `xc
    /// unpack` chose it (U9's aunpack rule travels the classic round trip
    /// the same way `--progress` does).
    pub destination_rule: crate::cli::DestinationRule,
    /// The profile word for the pack preflight, and how the pack
    /// destination was chosen. `None` unless `xc pack` set it (U19 travels
    /// the classic round trip the same way `--destination-rule` does).
    pub pack_profile: Option<String>,
    pub pack_derived: bool,
    pub metadata: MetadataPolicy,
    pub strict_metadata: bool,
    /// Collect extended attributes and ACLs from sources while packing.
    pub store_xattrs: bool,
    pub verbose: u8,
    pub quiet: bool,
    /// How progress renders. `Auto` is resolved at draw time, where the
    /// terminal and the job's elapsed time are both known.
    pub progress: crate::cli::ProgressMode,
    pub exclude: Vec<String>,
    pub exclude_from: Vec<PathBuf>,
    pub selection: Selection,
    pub directory: Option<PathBuf>,
    pub dereference: bool,
    /// Explicit policy for links the container cannot represent (A11).
    pub links: LinksPolicy,
    pub strip_components: u32,
    pub dry_run: bool,
    pub dry_run_json: bool,
    /// Keep OS junk when packing; by default `pack` leaves the fixed
    /// OS-junk list out (U12). `backup` always keeps (S23).
    pub include_junk: bool,
    /// Drop OS junk when restoring, counting it as skipped (U12).
    pub no_junk: bool,
    pub remove: bool,
    pub allow_partial: bool,
    pub stats: Option<String>,
    pub warnings: Vec<String>,
    pub entry_count: Option<u64>,
    pub normalized_argv: Vec<OsString>,
    pub buf_size: usize,
    /// Uncompressed bytes per `.xz` block. `None` uses the level's default,
    /// which is what the command line does; the engine lets a host override it
    /// per job rather than through `XC_XZ_BLOCK_SIZE`, which is process-wide.
    pub xz_block_size: Option<u64>,
    pub volume_size: Option<u64>,
    pub manifest: bool,
    pub manifest_signing_key: Option<PathBuf>,
    pub manifest_public_key: Option<PathBuf>,
    pub require_signature: bool,
    pub sink: Sink,
    pub source_mode: SourceMode,
    pub memory_cache: Option<Arc<HashMap<PathBuf, Vec<u8>>>>,
    pub password_source: Option<crate::password::Source>,
    /// This job's stop signal. Default is a token nobody holds, which is never
    /// tripped, so a `Job` built by `from_cli` behaves exactly as before: the
    /// command line stops on the process-global interrupt flag alone.
    pub cancel: crate::interrupt::CancelToken,
    /// Where structured progress goes, if anywhere. Empty for the CLI, which
    /// renders to stderr instead; set by `engine` so the same counters and the
    /// same background walk feed a program rather than a terminal.
    pub progress_sink: crate::progress::SinkHandle,
}

impl Job {
    /// Resolve secret input only when the selected archive implementation needs
    /// it. The source itself is safe to retain in plans and diagnostics.
    pub fn password(&self) -> Result<Option<crate::password::Secret>, Error> {
        self.password_source
            .as_ref()
            .map(crate::password::read)
            .transpose()
    }

    /// Apply `-C` for this job, at most once per directory.
    ///
    /// Several passes run before the work itself — validation, the U14
    /// preview, the restore — and each needs the same working directory.
    /// Each used to call `set_current_dir` on its own, which is correct only
    /// for an absolute path: a *relative* `-C` applied a second time
    /// resolves against the directory just entered, so `xc -x -C sub a.tar`
    /// died with "sub: No such file or directory" on every terminal and
    /// every dry run. Entering a directory is idempotent by nature; making
    /// the call idempotent too keeps every pass free to ask for it.
    pub fn enter_directory(&self) -> Result<(), Error> {
        let Some(dir) = &self.directory else {
            return Ok(());
        };
        static APPLIED: std::sync::Mutex<Option<PathBuf>> = std::sync::Mutex::new(None);
        let mut applied = APPLIED.lock().unwrap_or_else(|poison| poison.into_inner());
        if applied.as_deref() == Some(dir.as_path()) {
            return Ok(());
        }
        std::env::set_current_dir(dir).map_err(|e| Error::io_path(dir, e))?;
        *applied = Some(dir.clone());
        Ok(())
    }
}

impl Job {
    pub fn from_cli(cli: Cli, normalized_argv: Vec<OsString>) -> Result<Self, Error> {
        let mode = if cli.extract {
            Mode::Extract
        } else if cli.list {
            Mode::List
        } else if cli.test {
            Mode::Test
        } else {
            Mode::Create
        };
        let codec_flag = cli.codec_flag();
        let explicit_format = cli.format;
        let zip = cli.zip;
        let password_source = if let Some(path) = cli.password_file {
            Some(crate::password::Source::File(path))
        } else if let Some(name) = cli.password_env {
            Some(crate::password::Source::Environment(name))
        } else if let Some(fd) = cli.password_fd {
            Some(crate::password::Source::FileDescriptor(fd))
        } else if cli.password_prompt {
            Some(crate::password::Source::Prompt)
        } else {
            None
        };
        let files_from = cli.files_from.clone();
        let verbatim_files_from = cli.verbatim_files_from;
        let null_delimited = cli.null;
        // Capture these before create mode moves `cli.paths` out of the parsed
        // struct. They are all plain booleans, so the rest of `Cli` can still
        // be consumed normally below.
        let conflict_flags = (
            cli.force,
            cli.keep_existing,
            cli.overwrite,
            cli.overwrite_if_newer,
            cli.fail_on_conflict,
        );

        if cli.remove && mode != Mode::Create {
            return Err(Error::usage(
                "--remove is only valid when creating an archive",
            ));
        }
        if cli.allow_partial && mode != Mode::Create {
            return Err(Error::usage(
                "--allow-partial is only valid when creating an archive",
            ));
        }
        if cli.allow_partial && cli.remove {
            return Err(Error::usage("--allow-partial cannot be used with --remove"));
        }
        if cli.links == Some(crate::cli::LinksPolicy::Skip) && cli.remove {
            return Err(Error::usage(
                "--links skip cannot be used with --remove (skipped sources would be deleted)",
            ));
        }
        if cli.in_place && mode != Mode::Extract {
            return Err(Error::usage("--in-place is only valid when extracting"));
        }
        if cli.include_junk && mode != Mode::Create {
            return Err(Error::usage(
                "--include-junk is only valid when creating an archive",
            ));
        }
        if cli.no_junk && mode != Mode::Extract {
            return Err(Error::usage("--no-junk is only valid when extracting"));
        }
        if cli.raw_output_file && mode != Mode::Extract {
            return Err(Error::usage(
                "--raw-output-file is only valid when extracting",
            ));
        }
        if cli.json && !cli.dry_run && mode != Mode::Test {
            return Err(Error::usage("--json is only valid with --dry-run or -t"));
        }
        if cli.links.is_some() && mode != Mode::Create {
            return Err(Error::usage(
                "--links is only valid when creating an archive",
            ));
        }
        if !files_from.is_empty() && mode != Mode::Create {
            return Err(Error::usage(
                "--files-from is only valid when creating an archive",
            ));
        }
        if verbatim_files_from && files_from.is_empty() {
            return Err(Error::usage(
                "--verbatim-files-from requires --files-from FILE",
            ));
        }
        let metadata = MetadataPolicy::from_flags(&cli.preserve, &cli.no_preserve)?;
        if (!cli.preserve.is_empty() || !cli.no_preserve.is_empty()) && mode != Mode::Extract {
            return Err(Error::usage(
                "--preserve and --no-preserve are only valid when extracting",
            ));
        }

        let kind = match mode {
            Mode::Create => {
                if cli.paths.is_empty() {
                    return Err(Error::usage(
                        "create requires SOURCE... DEST or --files-from FILE DEST",
                    ));
                }
                if cli.paths.len() == 1 && files_from.is_empty() {
                    if !cli.create && Format::looks_like_archive(&cli.paths[0]) {
                        let mut copy = cli.paths[0].as_os_str().to_os_string();
                        copy.push("-copy.tar.zst");
                        let copy = PathBuf::from(copy);
                        return Err(Error::usage(format!(
                            "ambiguous one-path invocation {}: it could be an archive to unpack or a source to pack\n  \
                             unpack: `xc unpack {}`\n  \
                             pack:   `xc pack {} --output {}`{}",
                            crate::shell::quote(&cli.paths[0]),
                            crate::shell::quote(&cli.paths[0]),
                            crate::shell::quote(&cli.paths[0]),
                            crate::shell::quote(&copy),
                            crate::shell::unpastable_note(&[
                                cli.paths[0].as_path(),
                                copy.as_path()
                            ]),
                        )));
                    }
                    return Err(Error::usage(format!(
                        "missing destination (the last argument is the archive to write)\n  \
                         did you mean `xc pack {}`?",
                        crate::shell::quote(&cli.paths[0])
                    )));
                }
                let mut paths = cli.paths;
                let dest = paths.pop().expect("at least one positional path");
                let mut sources = paths;
                for file in &files_from {
                    sources.extend(source::read_file_list(
                        file,
                        null_delimited,
                        verbatim_files_from,
                    )?);
                }
                if sources.is_empty() {
                    return Err(Error::usage(
                        "create requires at least one source from SOURCE... or --files-from",
                    ));
                }
                if sources.iter().any(|s| s == &dest) {
                    return Err(Error::usage(format!(
                        "destination {} is also listed as a source",
                        crate::shell::quote(&dest)
                    )));
                }
                if !cli.force
                    && sources
                        .iter()
                        .any(|s| dest_lives_inside_source(dest.as_path(), s))
                {
                    return Err(Error::usage(format!(
                        "destination {} lives inside a source directory; \
                         that would include the archive in itself (pass --force to override)",
                        crate::shell::quote(&dest)
                    )));
                }
                Kind::Create { sources, dest }
            }
            Mode::Extract => {
                if cli.paths.is_empty() || cli.paths.len() > 2 {
                    return Err(Error::usage("extract requires ARCHIVE [DEST_DIR]"));
                }
                let archive = cli.paths[0].clone();
                let dest_dir = cli
                    .paths
                    .get(1)
                    .cloned()
                    .unwrap_or_else(|| PathBuf::from("."));
                Kind::Extract { archive, dest_dir }
            }
            Mode::List => {
                if cli.paths.len() != 1 {
                    return Err(Error::usage("list requires ARCHIVE"));
                }
                Kind::List {
                    archive: cli.paths[0].clone(),
                }
            }
            Mode::Test => {
                if cli.paths.len() != 1 {
                    return Err(Error::usage("test requires ARCHIVE"));
                }
                Kind::Test {
                    archive: cli.paths[0].clone(),
                }
            }
        };

        let mut warnings = Vec::new();
        let (container, codec) =
            resolve_format(explicit_format, codec_flag, zip, &kind, &mut warnings)?;
        if password_source.is_some() && !matches!(container, Container::SevenZ | Container::Zip) {
            return Err(Error::usage(
                "password input is only valid for 7z or ZIP archives",
            ));
        }
        if password_source.is_some() && container == Container::Zip && mode == Mode::Create {
            return Err(Error::usage(
                "ZIP creation with a password is unsupported; xc writes modern encrypted 7z instead",
            ));
        }
        if mode == Mode::Create && codec == Codec::Lz4 {
            return Err(Error::usage(
                "tar.lz4/lz4 compatibility support is read-only; creation is not supported",
            ));
        }
        if cli.raw_output_file && container != Container::Raw {
            return Err(Error::usage(
                "--raw-output-file requires a raw compressed stream",
            ));
        }
        if mode == Mode::Create
            && (!cli.include.is_empty() || !cli.member.is_empty() || !cli.members_from.is_empty())
        {
            return Err(Error::usage(
                "--include, --member, and --members-from are only valid for list, test, and extract",
            ));
        }
        if cli.null && files_from.is_empty() && cli.members_from.is_empty() {
            return Err(Error::usage(
                "--null requires --files-from FILE or --members-from FILE",
            ));
        }
        if container == Container::Raw
            && (!cli.include.is_empty()
                || !cli.member.is_empty()
                || !cli.members_from.is_empty()
                || (mode != Mode::Create && cli.null))
        {
            return Err(Error::usage(
                "member selection is not supported for raw compressed streams",
            ));
        }
        if let Kind::Create { dest, .. } = &kind
            && dest == Path::new("-")
            && matches!(container, Container::Zip | Container::SevenZ)
        {
            return Err(Error::usage(
                "ZIP and 7z output require a seekable output file; stdout streaming is not supported",
            ));
        }
        if matches!(&kind, Kind::Create { dest, .. } if dest == Path::new("-")) {
            warnings.push(
                "streaming archive bytes to stdout is not atomic; diagnostics remain on stderr"
                    .to_string(),
            );
        }
        if matches!(
            &kind,
            Kind::Extract { archive, .. } | Kind::List { archive } | Kind::Test { archive }
                if archive == Path::new("-")
        ) && matches!(container, Container::Zip | Container::SevenZ)
        {
            warnings.push(
                "seekable stdin input is spooled to a bounded temporary file before processing"
                    .to_string(),
            );
        }
        let selection = Selection::from_cli(
            &cli.include,
            &cli.member,
            &cli.members_from,
            cli.null,
            &cli.exclude,
            &cli.exclude_from,
            cli.require_match,
        )?;
        let conflict_policy = resolve_conflict_policy(conflict_flags, mode, container)?;
        if cli.in_place {
            warnings.push(
                "--in-place disables transactional extraction; a failed restore may leave partial output"
                    .to_string(),
            );
        }
        let (level, mut level_warnings) = resolve_level(codec, cli.level, cli.fast, cli.ultra)?;
        warnings.append(&mut level_warnings);

        if codec != Codec::Zstd {
            if cli.fast.is_some() {
                return Err(Error::usage("--fast is only valid with zstd"));
            }
            if cli.ultra {
                return Err(Error::usage("--ultra is only valid with zstd"));
            }
            if cli.long.is_some() {
                return Err(Error::usage("--long is only valid with zstd"));
            }
        }
        if codec != Codec::Xz && cli.extreme {
            return Err(Error::usage("--extreme is only valid with xz"));
        }

        let threads_requested = cli.threads;
        let threads = resolve_threads(threads_requested);
        // S25/U18: the single-threaded-codec guard lives here, on the one
        // resolution path both CLI surfaces share, so `--threads 4` with gzip
        // or bzip2 is refused identically whether it arrives as `pack
        // --threads 4` or `--gzip -T4`. `Codec::as_str` already names the
        // codec the user asked for (`gzip`, not the inferred `tar.gz`).
        if matches!(codec, Codec::Gzip | Codec::Bzip2) && threads_requested > 1 {
            return Err(Error::usage(format!(
                "format '{}' supports one encoder thread; use --threads 1, or tar.xz / a zstd format for multiple threads",
                codec.as_str(),
            )));
        }
        let buf_size = resolve_buf_size(cli.buf_size.as_ref())?;
        let volume_size = cli
            .volume_size
            .as_deref()
            .map(|s| {
                parse_human_bytes(s)
                    .and_then(|n| u64::try_from(n).ok())
                    .ok_or_else(|| {
                        Error::usage(format!(
                            "--volume-size '{s}' is invalid; use like 700M, 4G, or 1048576"
                        ))
                    })
            })
            .transpose()?;
        if volume_size == Some(0) {
            return Err(Error::usage("--volume-size must be greater than zero"));
        }
        if volume_size.is_some() && mode != Mode::Create {
            return Err(Error::usage(
                "--volume-size is only valid when creating an archive",
            ));
        }
        if volume_size.is_some()
            && matches!(&kind, Kind::Create { dest, .. } if dest == Path::new("-"))
        {
            return Err(Error::usage(
                "--volume-size requires a file destination, not stdout",
            ));
        }
        if cli.manifest && mode != Mode::Create {
            return Err(Error::usage(
                "--manifest is only valid when creating an archive",
            ));
        }
        if cli.manifest && container == Container::Raw {
            return Err(Error::usage(
                "--manifest requires a container archive (tar, ZIP, or 7z), not raw compression",
            ));
        }
        if cli.manifest && cli.allow_partial {
            return Err(Error::usage(
                "--manifest cannot be combined with --allow-partial because omitted entries would invalidate the manifest",
            ));
        }
        if cli.manifest && cli.links == Some(crate::cli::LinksPolicy::Skip) {
            return Err(Error::usage(
                "--manifest cannot be combined with --links skip because omitted entries would invalidate the manifest",
            ));
        }
        if cli.manifest_signing_key.is_some() && (!cli.manifest || mode != Mode::Create) {
            return Err(Error::usage(
                "--manifest-signing-key requires --manifest when creating an archive",
            ));
        }
        if cli.manifest_public_key.is_some() && mode != Mode::Test && mode != Mode::Extract {
            return Err(Error::usage(
                "--manifest-public-key is only valid with -t or -x",
            ));
        }
        if cli.require_signature && mode != Mode::Test && mode != Mode::Extract {
            return Err(Error::usage(
                "--require-signature is only valid with -t or -x",
            ));
        }
        if cli.require_signature && cli.manifest_public_key.is_none() {
            return Err(Error::usage(
                "--require-signature requires --manifest-public-key FILE",
            ));
        }

        if cli.dry_run
            && let Kind::Create { dest, .. } = &kind
        {
            if dest.is_dir() {
                warnings.push(format!(
                    "destination '{}' is a directory; create would refuse",
                    dest.display()
                ));
            } else if dest.exists() && !cli.force {
                warnings.push(format!(
                    "destination '{}' already exists; create would refuse without --force",
                    dest.display()
                ));
            }
        }

        // Counting entries means walking every source tree, and the only thing
        // that reads the result is one line of `--dry-run`/`--explain` output.
        // Paying it on every create -- including `-q`, where nothing prints it
        // -- cost a full extra traversal and one `statx` per file. `write_plan`
        // computes it on demand instead.
        let entry_count = None;

        Ok(Self {
            mode,
            kind,
            container,
            codec,
            level,
            threads,
            threads_requested,
            long: cli.long,
            ultra: cli.ultra,
            extreme: cli.extreme,
            force: cli.force,
            conflict_policy,
            in_place: cli.in_place,
            raw_output_file: cli.raw_output_file,
            destination_rule: cli
                .destination_rule
                .unwrap_or(crate::cli::DestinationRule::Explicit),
            pack_profile: cli.pack_profile,
            pack_derived: cli.pack_derived,
            metadata,
            strict_metadata: cli.strict_metadata,
            store_xattrs: cli.xattrs,
            verbose: cli.verbose,
            quiet: cli.quiet,
            progress: resolve_progress(cli.progress, cli.noprogress, cli.quiet)?,
            exclude: cli.exclude,
            exclude_from: cli.exclude_from,
            selection,
            directory: cli.directory,
            dereference: cli.dereference,
            links: cli.links.unwrap_or(crate::cli::LinksPolicy::Fail),
            strip_components: cli.strip_components,
            dry_run: cli.dry_run,
            dry_run_json: cli.json,
            include_junk: cli.include_junk,
            no_junk: cli.no_junk,
            remove: cli.remove,
            allow_partial: cli.allow_partial,
            stats: cli.stats,
            warnings,
            entry_count,
            normalized_argv,
            buf_size,
            xz_block_size: None,
            volume_size,
            manifest: cli.manifest,
            manifest_signing_key: cli.manifest_signing_key,
            manifest_public_key: cli.manifest_public_key,
            require_signature: cli.require_signature,
            sink: Sink::File,
            source_mode: SourceMode::Warm,
            memory_cache: None,
            password_source,
            cancel: crate::interrupt::CancelToken::new(),
            progress_sink: crate::progress::SinkHandle::default(),
        })
    }

    pub fn write_plan(&self, mut w: impl Write) -> io::Result<()> {
        writeln!(w, "dry-run: no writes")?;
        for warn in &self.warnings {
            writeln!(w, "warning: {warn}")?;
        }
        writeln!(w, "mode:      {}", self.mode)?;
        writeln!(w, "container: {}", self.container.as_str())?;
        writeln!(w, "codec:     {}", self.codec.as_str())?;
        writeln!(w, "level:     {}", self.level)?;
        // `--threads` sizes the codec's worker pool only. Walking, reading and
        // framing sources are single-threaded, which is the ceiling on
        // metadata-heavy trees -- say so rather than implying the whole pack
        // scales with the number given.
        if matches!(self.codec, Codec::Gzip | Codec::Bzip2) {
            writeln!(w, "threads:   1 ({} ignores -T)", self.codec.as_str())?;
        } else if self.threads_requested == 0 {
            writeln!(
                w,
                "threads:   {} codec workers (requested 0, all cores); source read is serial",
                self.threads
            )?;
        } else {
            writeln!(
                w,
                "threads:   {} codec workers; source read is serial",
                self.threads
            )?;
        }
        // Multithreaded xz is the one setting here that silently trades
        // compression for speed: each block restarts the dictionary, so more
        // threads means a larger archive. How much larger depends on the
        // input, so the size cannot be predicted -- but the mechanism can be
        // named, along with the memory, which at preset 9 is most of a
        // gigabyte per worker. Say both before the machine finds out.
        if self.codec == Codec::Xz && self.threads > 1 {
            let block = crate::codec::xz::block_size(self.level);
            writeln!(
                w,
                "xz blocks: {} each; more threads means more blocks and a larger archive",
                crate::stats::fmt_bytes(block),
            )?;
            writeln!(
                w,
                "memory:    up to {} ({} xz workers; less when the input is under {} blocks)",
                crate::stats::fmt_bytes(crate::codec::xz::estimated_memory(
                    self.level,
                    self.threads
                )),
                self.threads,
                self.threads
            )?;
        }
        if let Some(n) = self.long {
            writeln!(w, "long:      {n}")?;
        }
        if self.ultra {
            writeln!(w, "ultra:     true")?;
        }
        if self.extreme {
            writeln!(w, "extreme:   true")?;
        }
        writeln!(
            w,
            "buf_size:  {} ({} bytes)",
            crate::stats::fmt_bytes(self.buf_size as u64),
            self.buf_size
        )?;
        if let Some(size) = self.volume_size {
            writeln!(
                w,
                "volume:    {} ({} bytes)",
                crate::stats::fmt_bytes(size),
                size
            )?;
        }
        if self.manifest {
            writeln!(w, "manifest:  embedded SHA-256 content and metadata")?;
        }
        match &self.kind {
            Kind::Create { sources, dest } => {
                write!(w, "sources:   ")?;
                for (i, s) in sources.iter().enumerate() {
                    if i > 0 {
                        write!(w, " ")?;
                    }
                    write!(w, "{}", s.display())?;
                }
                writeln!(w)?;
                writeln!(w, "dest:      {}", dest.display())?;
                // U12: the junk filter is a named source policy (A17).
                if self.include_junk {
                    writeln!(w, "junk:      kept (--include-junk)")?;
                } else {
                    writeln!(w, "junk:      excluded OS-junk (--include-junk keeps)")?;
                }
            }
            Kind::Extract { archive, dest_dir } => {
                writeln!(w, "archive:   {}", archive.display())?;
                writeln!(w, "dest:      {}", dest_dir.display())?;
                // U12: the restore-side policy, named (A17).
                if self.no_junk {
                    writeln!(w, "junk:      dropped (--no-junk)")?;
                } else {
                    writeln!(w, "junk:      restored (--no-junk drops)")?;
                }
            }
            Kind::List { archive } | Kind::Test { archive } => {
                writeln!(w, "archive:   {}", archive.display())?;
            }
        }
        // Computed here rather than at construction: this is the only reader.
        let entries = self.entry_count.or_else(|| match &self.kind {
            Kind::Create { sources, .. } => count_entries(sources),
            _ => None,
        });
        if let Some(n) = entries {
            writeln!(w, "entries:   {n}")?;
        }
        if let Some(dir) = &self.directory {
            writeln!(w, "chdir:     {}", dir.display())?;
        }
        if !self.exclude.is_empty() {
            writeln!(w, "exclude:   {}", self.exclude.join(" "))?;
        }
        if !self.exclude_from.is_empty() {
            write!(w, "exclude-from: ")?;
            for (i, p) in self.exclude_from.iter().enumerate() {
                if i > 0 {
                    write!(w, " ")?;
                }
                write!(w, "{}", p.display())?;
            }
            writeln!(w)?;
        }
        if self.selection.has_positive_selection() {
            writeln!(w, "selection:  include/exact (exclude wins)")?;
        }
        if self.force {
            writeln!(w, "force:     true")?;
        }
        if self.mode == Mode::Extract {
            writeln!(w, "conflicts: {}", self.conflict_policy.as_str())?;
            writeln!(w, "in-place:  {}", self.in_place)?;
            writeln!(
                w,
                "preserve:  mode={}, times={}, ownership={}, xattrs={}, acls={}, security={}",
                self.metadata.mode,
                self.metadata.times,
                self.metadata.ownership,
                self.metadata.xattrs,
                self.metadata.acls,
                self.metadata.security
            )?;
            if self.strict_metadata {
                writeln!(w, "strict-metadata: true")?;
            }
        }
        if self.mode == Mode::Create && self.strict_metadata {
            writeln!(w, "strict-metadata: true")?;
        }
        if self.verbose > 0 {
            writeln!(w, "verbose:   {}", self.verbose)?;
        }
        writeln!(
            w,
            "progress:  {}",
            match self.progress {
                crate::cli::ProgressMode::Auto => "auto (bar on a terminal, plain otherwise)",
                crate::cli::ProgressMode::Bar => "bar",
                crate::cli::ProgressMode::Plain => "plain",
                crate::cli::ProgressMode::Off => "off",
            }
        )?;
        if self.quiet {
            writeln!(w, "quiet:     true")?;
        }
        if self.dereference {
            writeln!(w, "deref:     true")?;
        }
        if self.mode == Mode::Create && self.container != Container::Raw {
            writeln!(
                w,
                "links:     {}",
                match self.links {
                    crate::cli::LinksPolicy::Fail => "fail",
                    crate::cli::LinksPolicy::Skip => "skip",
                    crate::cli::LinksPolicy::Dereference => "dereference",
                }
            )?;
        }
        if self.strip_components > 0 {
            writeln!(w, "strip:     {}", self.strip_components)?;
        }
        if self.remove {
            writeln!(w, "remove:    true")?;
        }
        if self.allow_partial {
            writeln!(w, "partial:   allowed")?;
        }
        if self.stats.is_some() {
            writeln!(w, "stats:     true")?;
        }
        write!(w, "argv:      ")?;
        for (i, a) in self.normalized_argv.iter().enumerate() {
            if i > 0 {
                write!(w, " ")?;
            }
            write!(w, "{}", a.to_string_lossy())?;
        }
        writeln!(w)?;
        Ok(())
    }

    pub fn write_json_plan(
        &self,
        mut w: impl Write,
        preview: Option<&crate::archive::ExtractPreview>,
    ) -> io::Result<()> {
        let kind = match &self.kind {
            Kind::Create { sources, dest } => serde_json::json!({
                "sources": sources.iter().map(|path| path.display().to_string()).collect::<Vec<_>>(),
                "destination": dest.display().to_string(),
            }),
            Kind::Extract { archive, dest_dir } => {
                let mut operation = serde_json::json!({
                    "archive": archive.display().to_string(),
                    "destination": dest_dir.display().to_string(),
                    "destination_rule": self.destination_rule.as_str(),
                });
                // U14: the machine plan carries the same top-level entries
                // the TTY block shows.
                if let Some(preview) = preview {
                    operation["top_level"] = serde_json::json!(
                        preview
                            .tops
                            .iter()
                            .map(|top| serde_json::json!({
                                "name": top.name,
                                "type": if top.is_dir { "directory" } else { "file" },
                                "entries": top.entries,
                                "bytes": top.bytes,
                                "junk": top.junk,
                            }))
                            .collect::<Vec<_>>()
                    );
                }
                operation
            }
            Kind::List { archive } | Kind::Test { archive } => serde_json::json!({
                "archive": archive.display().to_string(),
            }),
        };
        let document = serde_json::json!({
            "schema_version": "xc.dry-run.v1",
            "validated": true,
            "mode": self.mode.to_string(),
            "container": self.container.as_str(),
            "codec": self.codec.as_str(),
            "level": self.level,
            "threads": self.threads,
            "buffer_size": self.buf_size,
            "warnings": self.warnings,
            "operation": kind,
        });
        let text = serde_json::to_string_pretty(&document)
            .map_err(|error| io::Error::other(error.to_string()))?;
        writeln!(w, "{text}")
    }

    /// `-q` suppresses per-entry logging.
    pub fn verbosity(&self) -> u8 {
        if self.quiet { 0 } else { self.verbose }
    }

    pub fn tuning(&self) -> crate::codec::Tuning {
        crate::codec::Tuning {
            level: self.level,
            threads: self.threads,
            long: self.long,
            extreme: self.extreme,
            block_size: self.xz_block_size,
        }
    }

    /// Build a `Job` for `xc bench`. Benchmark mode writes to a scratch dir,
    /// never to a user-supplied `DEST`; it implicitly uses `--force` and never
    /// reaches `--remove`. Wired at the `plan.rs` boundary per backlog.
    pub fn for_bench(
        bench: crate::cli::BenchCli,
        dest: PathBuf,
        normalized_argv: Vec<OsString>,
    ) -> Result<Self, Error> {
        let codec_flag = bench.codec_flag();
        let sources = bench.sources;
        if sources.is_empty() {
            return Err(Error::usage("bench requires SOURCE"));
        }
        for s in &sources {
            std::fs::symlink_metadata(s).map_err(|e| Error::io_path(s, e))?;
        }
        // Bench always creates; infer container from source shape when using a
        // stream codec, otherwise honor the explicit container.
        let kind = Kind::Create {
            sources: sources.clone(),
            dest: dest.clone(),
        };
        let mut warnings = Vec::new();
        let (container, codec) = match codec_flag {
            Some(CodecFlag::SevenZ) => (Container::SevenZ, Codec::None),
            Some(CodecFlag::Tar) => (Container::Tar, Codec::None),
            Some(CodecFlag::Bzip2) => {
                let c = if sources.len() == 1 && sources[0].is_file() {
                    Container::Raw
                } else {
                    Container::Tar
                };
                (c, Codec::Bzip2)
            }
            Some(CodecFlag::Zstd) => {
                let c = if sources.len() == 1 && sources[0].is_file() {
                    Container::Raw
                } else {
                    Container::Tar
                };
                (c, Codec::Zstd)
            }
            Some(CodecFlag::Gzip) => {
                let c = if sources.len() == 1 && sources[0].is_file() {
                    Container::Raw
                } else {
                    Container::Tar
                };
                (c, Codec::Gzip)
            }
            Some(CodecFlag::Xz) => {
                let c = if sources.len() == 1 && sources[0].is_file() {
                    Container::Raw
                } else {
                    Container::Tar
                };
                (c, Codec::Xz)
            }
            None => {
                // Default for bench is zstd, matching the matrix in README.
                let c = if sources.len() == 1 && sources[0].is_file() {
                    Container::Raw
                } else {
                    Container::Tar
                };
                (c, Codec::Zstd)
            }
        };
        // Reuse the same level/threads resolution as `from_cli` so bench and
        // create agree on clamping, --ultra, --fast, etc.
        let (level, mut lw) = resolve_level(codec, bench.level, bench.fast, bench.ultra)?;
        warnings.append(&mut lw);
        if codec != Codec::Zstd {
            if bench.fast.is_some() {
                return Err(Error::usage("--fast is only valid with zstd"));
            }
            if bench.ultra {
                return Err(Error::usage("--ultra is only valid with zstd"));
            }
            if bench.long.is_some() {
                return Err(Error::usage("--long is only valid with zstd"));
            }
        }
        if codec != Codec::Xz && bench.extreme {
            return Err(Error::usage("--extreme is only valid with xz"));
        }
        let threads_requested = bench
            .threads
            .parse::<u32>()
            .map_err(|_| Error::usage(format!("--threads '{}' invalid", bench.threads)))?;
        let threads = resolve_threads(threads_requested);
        let buf_size = resolve_buf_size(bench.buf_size.as_ref())?;
        let sink = match bench.sink.as_deref() {
            None => Sink::File,
            Some(s) if s.eq_ignore_ascii_case("null") => Sink::Null,
            Some(s) => return Err(Error::usage(format!("--sink '{s}' invalid; use null"))),
        };
        let source_mode = match bench.source_mode.to_ascii_lowercase().as_str() {
            "cold" => SourceMode::Cold,
            "warm" => SourceMode::Warm,
            "memory" => SourceMode::Memory,
            other => {
                return Err(Error::usage(format!(
                    "--source-mode '{other}' invalid; use cold,warm,memory"
                )));
            }
        };
        // Preload before any benchmark timer starts. Arc keeps sweep configs
        // cheap to clone while preserving one immutable corpus image.
        let memory_cache = if source_mode == SourceMode::Memory {
            const MEMORY_LIMIT: u64 = 512 * 1024 * 1024; // 512 MiB
            let walked = crate::source::walk(
                &sources,
                &crate::source::WalkOptions {
                    dereference: bench.dereference,
                    exclude: &bench.exclude,
                    exclude_from: &bench.exclude_from,
                    allow_partial: false,
                    junk: false,
                },
            )?;
            let total = crate::source::summarize_walked(&walked).logical_bytes;
            if total > MEMORY_LIMIT {
                return Err(Error::usage(format!(
                    "--source-mode memory: corpus {} exceeds limit {} ({}); refusing to preload into RAM",
                    crate::stats::fmt_bytes(total),
                    crate::stats::fmt_bytes(MEMORY_LIMIT),
                    total
                )));
            }
            let mut cache = HashMap::new();
            for entry in walked.entries {
                if entry.src.is_file() {
                    let data =
                        std::fs::read(&entry.src).map_err(|e| Error::io_path(&entry.src, e))?;
                    cache.insert(entry.src, data);
                }
            }
            Some(Arc::new(cache))
        } else {
            None
        };
        let entry_count = count_entries(&sources);
        Ok(Self {
            mode: Mode::Create,
            kind,
            container,
            codec,
            level,
            threads,
            threads_requested,
            long: bench.long,
            ultra: bench.ultra,
            extreme: bench.extreme,
            force: true,
            conflict_policy: ConflictPolicy::Overwrite,
            in_place: false,
            raw_output_file: false,
            destination_rule: crate::cli::DestinationRule::Explicit,
            pack_profile: None,
            pack_derived: false,
            metadata: MetadataPolicy::default(),
            strict_metadata: false,
            store_xattrs: false,
            verbose: 0,
            quiet: true,
            // `xc bench` measures; a redraw in the middle of a timed run is
            // noise in the thing being measured.
            progress: crate::cli::ProgressMode::Off,
            exclude: bench.exclude,
            exclude_from: bench.exclude_from,
            selection: Selection::from_cli(&[], &[], &[], false, &[], &[], false)?,
            directory: None,
            dereference: bench.dereference,
            links: crate::cli::LinksPolicy::Fail,
            strip_components: 0,
            dry_run: false,
            dry_run_json: false,
            include_junk: false,
            no_junk: false,
            remove: false,
            allow_partial: false,
            stats: bench.stats,
            warnings,
            entry_count,
            normalized_argv,
            buf_size,
            xz_block_size: None,
            sink,
            source_mode,
            memory_cache,
            password_source: None,
            volume_size: None,
            manifest: false,
            manifest_signing_key: None,
            manifest_public_key: None,
            require_signature: false,
            cancel: crate::interrupt::CancelToken::new(),
            progress_sink: crate::progress::SinkHandle::default(),
        })
    }
}

/// Constructors that do not go through argv.
///
/// [`Job::from_cli`] is a clap consumer: it validates flag *combinations*,
/// reports usage errors in the command line's words, and depends on `Cli`
/// existing. An embedder has none of those things — it has values. These build
/// the same `Job` from the values directly, reusing the very resolvers
/// `from_cli` uses (`resolve_format`, `resolve_level`, `resolve_threads`,
/// `resolve_buf_size`, `resolve_conflict_policy`) so the two paths cannot drift
/// on what a format, a level, or a thread count means.
///
/// The defaults are the ones `from_cli` produces when no flag is given, which
/// `tests/engine.rs` pins by diffing a constructed job's [`Job::write_plan`]
/// against the binary's own `--dry-run`.
impl Job {
    /// Shared field defaults. Only `mode`, `kind`, `container`, `codec`,
    /// `level`, `threads`, `conflict_policy` and `warnings` are decided by the
    /// caller-facing constructors; everything else is the no-flag value.
    fn with_defaults(
        mode: Mode,
        kind: Kind,
        container: Container,
        codec: Codec,
        level: i32,
        warnings: Vec<String>,
    ) -> Result<Self, Error> {
        let conflict_policy =
            resolve_conflict_policy((false, false, false, false, false), mode, container)?;
        Ok(Self {
            mode,
            kind,
            container,
            codec,
            level,
            threads: resolve_threads(0),
            threads_requested: 0,
            long: None,
            ultra: false,
            extreme: false,
            force: false,
            conflict_policy,
            in_place: false,
            raw_output_file: false,
            destination_rule: crate::cli::DestinationRule::Explicit,
            pack_profile: None,
            pack_derived: false,
            metadata: MetadataPolicy::default(),
            strict_metadata: false,
            store_xattrs: false,
            verbose: 0,
            quiet: false,
            progress: crate::cli::ProgressMode::Auto,
            exclude: Vec::new(),
            exclude_from: Vec::new(),
            selection: Selection::from_cli(&[], &[], &[], false, &[], &[], false)?,
            directory: None,
            dereference: false,
            links: LinksPolicy::Fail,
            strip_components: 0,
            dry_run: false,
            dry_run_json: false,
            include_junk: false,
            no_junk: false,
            remove: false,
            allow_partial: false,
            stats: None,
            warnings,
            entry_count: None,
            normalized_argv: Vec::new(),
            buf_size: resolve_buf_size(None)?,
            xz_block_size: None,
            volume_size: None,
            manifest: false,
            manifest_signing_key: None,
            manifest_public_key: None,
            require_signature: false,
            sink: Sink::File,
            source_mode: SourceMode::Warm,
            memory_cache: None,
            password_source: None,
            cancel: crate::interrupt::CancelToken::new(),
            progress_sink: crate::progress::SinkHandle::default(),
        })
    }

    /// A create job. `format` overrides what `dest`'s suffix implies; `None`
    /// infers from the suffix exactly as the command line does, and fails the
    /// same way when the suffix says nothing.
    ///
    /// The two refusals `from_cli` makes here are kept: a destination that is
    /// also a source, and a destination inside a source directory (which would
    /// archive the archive). Both are about what the filesystem would do, not
    /// about argv, so an embedder wants them too.
    pub fn create(
        sources: Vec<PathBuf>,
        dest: PathBuf,
        format: Option<crate::cli::ArchiveFormat>,
    ) -> Result<Self, Error> {
        if sources.is_empty() {
            return Err(Error::usage("create requires at least one source"));
        }
        if sources.iter().any(|source| source == &dest) {
            return Err(Error::usage(format!(
                "destination {} is also listed as a source",
                crate::shell::quote(&dest)
            )));
        }
        if sources
            .iter()
            .any(|source| dest_lives_inside_source(dest.as_path(), source))
        {
            return Err(Error::usage(format!(
                "destination {} lives inside a source directory; \
                 that would include the archive in itself (pass force to override)",
                crate::shell::quote(&dest)
            )));
        }
        let kind = Kind::Create { sources, dest };
        let mut warnings = Vec::new();
        let (container, codec) = resolve_format(format, None, false, &kind, &mut warnings)?;
        if codec == Codec::Lz4 {
            return Err(Error::usage(
                "tar.lz4/lz4 compatibility support is read-only; creation is not supported",
            ));
        }
        let (level, mut level_warnings) = resolve_level(codec, None, None, false)?;
        warnings.append(&mut level_warnings);
        Self::with_defaults(Mode::Create, kind, container, codec, level, warnings)
    }

    /// An extract job. The container is sniffed from the archive at open time;
    /// what is resolved here is only the hint that `open` starts from.
    pub fn extract(archive: PathBuf, dest_dir: PathBuf) -> Result<Self, Error> {
        Self::read_job(Mode::Extract, Kind::Extract { archive, dest_dir })
    }

    pub fn list(archive: PathBuf) -> Result<Self, Error> {
        Self::read_job(Mode::List, Kind::List { archive })
    }

    pub fn test(archive: PathBuf) -> Result<Self, Error> {
        Self::read_job(Mode::Test, Kind::Test { archive })
    }

    fn read_job(mode: Mode, kind: Kind) -> Result<Self, Error> {
        let mut warnings = Vec::new();
        let (container, codec) = resolve_format(None, None, false, &kind, &mut warnings)?;
        let (level, mut level_warnings) = resolve_level(codec, None, None, false)?;
        warnings.append(&mut level_warnings);
        Self::with_defaults(mode, kind, container, codec, level, warnings)
    }

    /// Attach a per-job stop signal. Chainable so a caller can build and
    /// configure in one expression.
    #[must_use]
    pub fn with_cancel(mut self, cancel: crate::interrupt::CancelToken) -> Self {
        self.cancel = cancel;
        self
    }

    /// Send structured progress to `sink` instead of drawing on stderr.
    #[must_use]
    pub fn with_progress_sink(
        mut self,
        sink: std::sync::Arc<dyn crate::progress::ProgressSink>,
    ) -> Self {
        self.progress_sink = crate::progress::SinkHandle::new(sink);
        self
    }

    /// Set the password source, refusing the combinations `from_cli` refuses:
    /// xc reads passwords only for 7z and ZIP, and writes them only to 7z.
    pub fn set_password(&mut self, source: crate::password::Source) -> Result<(), Error> {
        if !matches!(self.container, Container::SevenZ | Container::Zip) {
            return Err(Error::usage(
                "password input is only valid for 7z or ZIP archives",
            ));
        }
        if self.container == Container::Zip && self.mode == Mode::Create {
            return Err(Error::usage(
                "ZIP creation with a password is unsupported; xc writes modern encrypted 7z instead",
            ));
        }
        self.password_source = Some(source);
        Ok(())
    }

    /// True when this job has been asked to stop, by its own token or by a
    /// process-wide interrupt.
    pub fn cancelled(&self) -> bool {
        self.cancel.is_cancelled() || crate::archive::was_interrupted()
    }
}

fn resolve_conflict_policy(
    (force, keep_existing, overwrite, overwrite_if_newer, fail_on_conflict): (
        bool,
        bool,
        bool,
        bool,
        bool,
    ),
    mode: Mode,
    container: Container,
) -> Result<ConflictPolicy, Error> {
    let explicit = keep_existing || overwrite || overwrite_if_newer || fail_on_conflict;
    if mode != Mode::Extract {
        if explicit {
            return Err(Error::usage(
                "--keep-existing, --overwrite, --overwrite-if-newer, and --fail-on-conflict are only valid when extracting",
            ));
        }
        return Ok(ConflictPolicy::KeepExisting);
    }

    if force && container != Container::Raw {
        return Err(Error::usage(
            "--force does not control archive extraction; use --overwrite, --overwrite-if-newer, or --keep-existing",
        ));
    }
    if force && explicit {
        return Err(Error::usage(
            "--force conflicts with an explicit extraction conflict policy",
        ));
    }

    if overwrite {
        Ok(ConflictPolicy::Overwrite)
    } else if overwrite_if_newer {
        Ok(ConflictPolicy::OverwriteIfNewer)
    } else if fail_on_conflict {
        Ok(ConflictPolicy::FailOnConflict)
    } else if force {
        // Preserve the existing raw-stream compatibility behavior without
        // making `--force` a recursive archive-extraction flag.
        Ok(ConflictPolicy::Overwrite)
    } else {
        Ok(ConflictPolicy::KeepExisting)
    }
}

pub(crate) fn resolve_format(
    explicit: Option<ArchiveFormat>,
    flag: Option<CodecFlag>,
    zip: bool,
    kind: &Kind,
    warnings: &mut Vec<String>,
) -> Result<(Container, Codec), Error> {
    let dest_for_infer: Option<&Path> = match kind {
        Kind::Create { dest, .. } => Some(dest),
        Kind::Extract { archive, .. } | Kind::List { archive } | Kind::Test { archive } => {
            Some(archive)
        }
    };
    let inferred = dest_for_infer.and_then(Format::from_path);

    if let Some(explicit) = explicit {
        return Ok(explicit.format());
    }

    if zip {
        if let Some(inf) = inferred
            && inf.container != Container::Zip
        {
            let name = dest_for_infer.unwrap().display();
            warnings.push(format!(
                "destination '{name}' suggests {}, but zip was given; using zip",
                inf.describe()
            ));
        }
        return Ok((Container::Zip, Codec::None));
    }

    if let (Some(flag), Some(inf)) = (flag, inferred) {
        let flag_desc = match flag {
            CodecFlag::Zstd => "zstd",
            CodecFlag::Gzip => "gzip",
            CodecFlag::Bzip2 => "bzip2",
            CodecFlag::Xz => "xz",
            CodecFlag::SevenZ => "7z",
            CodecFlag::Tar => "tar",
        };
        let mismatch = match flag {
            CodecFlag::Zstd => inf.codec != Codec::Zstd,
            CodecFlag::Gzip => inf.codec != Codec::Gzip,
            CodecFlag::Bzip2 => inf.codec != Codec::Bzip2,
            CodecFlag::Xz => inf.codec != Codec::Xz,
            CodecFlag::SevenZ => inf.container != Container::SevenZ,
            CodecFlag::Tar => inf.container != Container::Tar || inf.codec != Codec::None,
        };
        // A `.rar` destination is not a codec mismatch to warn about and
        // carry on from — nothing can write one. Saying "using zstd" and then
        // refusing in the next breath is two contradictory messages for one
        // problem.
        if inf.container == Container::Rar {
            return Err(crate::archive::rar_creation_refused());
        }
        if mismatch {
            let name = dest_for_infer.unwrap().display();
            warnings.push(format!(
                "destination '{name}' suggests {}, but {flag_desc} was given; using {flag_desc}",
                inf.describe()
            ));
        }
    }

    match flag {
        Some(CodecFlag::SevenZ) => Ok((Container::SevenZ, Codec::None)),
        Some(CodecFlag::Tar) => Ok((Container::Tar, Codec::None)),
        Some(CodecFlag::Zstd) => Ok((
            infer_container(kind, inferred, /*stream*/ true),
            Codec::Zstd,
        )),
        Some(CodecFlag::Gzip) => Ok((infer_container(kind, inferred, true), Codec::Gzip)),
        Some(CodecFlag::Bzip2) => Ok((infer_container(kind, inferred, true), Codec::Bzip2)),
        Some(CodecFlag::Xz) => Ok((infer_container(kind, inferred, true), Codec::Xz)),
        None => match inferred {
            Some(fmt) => Ok((fmt.container, fmt.codec)),
            None => match kind {
                // Extract/list/test can sniff magic; create still needs a dest hint.
                Kind::Extract { .. } | Kind::List { .. } | Kind::Test { .. } => {
                    Ok((Container::Raw, Codec::None))
                }
                Kind::Create { .. } => {
                    let name = dest_for_infer
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "<unknown>".into());
                    Err(Error::usage(format!(
                        "cannot infer codec from '{name}'; pass --zstd, --gzip, --xz, --7z, --zip, or --tar"
                    )))
                }
            },
        },
    }
}

pub(crate) fn infer_container(
    kind: &Kind,
    inferred: Option<Format>,
    stream_codec: bool,
) -> Container {
    if let Some(fmt) = inferred {
        match fmt.container {
            Container::Tar => return Container::Tar,
            Container::SevenZ if !stream_codec => return Container::SevenZ,
            Container::SevenZ => {
                // dest looked like 7z but a stream codec flag won
            }
            Container::Zip if !stream_codec => return Container::Zip,
            Container::Zip => {
                // dest looked like zip but a stream codec flag won
            }
            // Read-only: a `.rar` destination is refused rather than inferred
            // into some other container, so the error names the real problem.
            Container::Rar => return Container::Rar,
            Container::Raw => {
                if let Kind::Create { sources, .. } = kind {
                    if sources.len() == 1 && !sources[0].is_dir() {
                        return Container::Raw;
                    }
                    return Container::Tar;
                }
                return Container::Raw;
            }
        }
    }
    match kind {
        Kind::Create { sources, .. } => {
            if sources.len() == 1 && sources[0].is_file() {
                Container::Raw
            } else {
                Container::Tar
            }
        }
        _ => Container::Tar,
    }
}

/// `--progress`, `--noprogress` and `-q` all speak to the same setting, so
/// they are reconciled once here rather than at each draw site.
///
/// `-q` means "errors only", which subsumes progress; it wins silently.
/// `--noprogress` is `--progress off` by another name, so pairing it with an
/// explicit mode that is not `off` is a contradiction rather than a precedence
/// question, and is refused.
pub fn resolve_progress(
    mode: Option<crate::cli::ProgressMode>,
    noprogress: bool,
    quiet: bool,
) -> Result<crate::cli::ProgressMode, Error> {
    use crate::cli::ProgressMode;
    if noprogress && matches!(mode, Some(m) if m != ProgressMode::Off) {
        return Err(Error::usage(
            "--noprogress and --progress disagree; --noprogress is --progress off",
        ));
    }
    if quiet || noprogress {
        return Ok(ProgressMode::Off);
    }
    Ok(mode.unwrap_or(ProgressMode::Auto))
}

pub fn resolve_level(
    codec: Codec,
    level: Option<u32>,
    fast: Option<u32>,
    ultra: bool,
) -> Result<(i32, Vec<String>), Error> {
    if fast.is_some() && level.is_some() {
        return Err(Error::usage(
            "--fast and --level cannot both be set; pick one",
        ));
    }
    let mut warnings = Vec::new();
    if let Some(n) = fast {
        let n = n.max(1);
        return Ok((-(n as i32), warnings));
    }
    let requested = level.unwrap_or(3);
    let (min, max) = match codec {
        Codec::Zstd => {
            if (20..=22).contains(&requested) && !ultra {
                return Err(Error::usage(format!(
                    "zstd level {requested} requires --ultra"
                )));
            }
            let max = if ultra { 22 } else { 19 };
            (1u32, max)
        }
        Codec::Gzip | Codec::Bzip2 => (1, 9),
        Codec::Xz | Codec::Lz4 | Codec::None => (0, 9),
    };
    // uncompressed tar: level is unused; still record the number
    let mut resolved = requested;
    if codec == Codec::Zstd && requested == 0 {
        resolved = 3;
    } else if requested < min {
        warnings.push(format!(
            "level {requested} clamped to {min} for {}",
            codec.as_str()
        ));
        resolved = min;
    } else if requested > max {
        warnings.push(format!(
            "level {requested} clamped to {max} for {}",
            codec.as_str()
        ));
        resolved = max;
    }
    Ok((resolved as i32, warnings))
}

pub fn resolve_threads(requested: u32) -> u32 {
    if requested == 0 {
        std::thread::available_parallelism()
            .map(|n| n.get() as u32)
            .unwrap_or(1)
            .max(1)
    } else {
        requested
    }
}

pub(crate) fn parse_human_bytes(s: &str) -> Option<usize> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    // handle plain number
    // check suffix
    let lower = s.to_ascii_lowercase();
    // strip trailing 'b' if present (e.g. "64k" vs "64kb" vs "64kib")
    let (num_part, mult) = if lower.ends_with("kib") {
        (&s[..s.len() - 3], 1024)
    } else if lower.ends_with("mib") {
        (&s[..s.len() - 3], 1024 * 1024)
    } else if lower.ends_with("gib") {
        (&s[..s.len() - 3], 1024 * 1024 * 1024)
    } else if lower.ends_with("kb") {
        (&s[..s.len() - 2], 1000)
    } else if lower.ends_with("mb") {
        (&s[..s.len() - 2], 1000 * 1000)
    } else if lower.ends_with("gb") {
        (&s[..s.len() - 2], 1000 * 1000 * 1000)
    } else if lower.ends_with('k') {
        (&s[..s.len() - 1], 1024)
    } else if lower.ends_with('m') {
        (&s[..s.len() - 1], 1024 * 1024)
    } else if lower.ends_with('g') {
        (&s[..s.len() - 1], 1024 * 1024 * 1024)
    } else if lower.ends_with('b') {
        (&s[..s.len() - 1], 1)
    } else {
        (s, 1)
    };
    let n: f64 = num_part.trim().parse().ok()?;
    if !n.is_finite() || n < 0.0 || n > usize::MAX as f64 / mult as f64 {
        return None;
    }
    let bytes = (n * mult as f64) as usize;
    Some(bytes)
}

pub(crate) fn resolve_buf_size(opt: Option<&String>) -> Result<usize, Error> {
    const DEFAULT: usize = 1 << 20;
    const MIN: usize = 4096;
    if let Some(s) = opt {
        let v = parse_human_bytes(s).ok_or_else(|| {
            Error::usage(format!("--buf-size '{s}' invalid; use like 64k, 1M, 4M"))
        })?;
        if v < MIN {
            return Err(Error::usage(format!(
                "--buf-size {v} too small; minimum is {MIN}"
            )));
        }
        return Ok(v);
    }
    if let Ok(env) = std::env::var("XC_BUF_SIZE")
        && let Some(v) = parse_human_bytes(&env).or_else(|| env.parse::<usize>().ok())
        && v >= MIN
    {
        return Ok(v);
    }
    Ok(DEFAULT)
}

pub(crate) fn dest_lives_inside_source(dest: &Path, source: &Path) -> bool {
    dest.starts_with(source)
}

pub(crate) fn count_entries(sources: &[PathBuf]) -> Option<u64> {
    if sources.iter().any(|s| !s.exists()) {
        return None;
    }
    let mut n = 0u64;
    for s in sources {
        if s.is_file() {
            n += 1;
            continue;
        }
        for ent in walkdir::WalkDir::new(s) {
            if ent.is_ok() {
                n += 1;
            }
        }
    }
    Some(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::argv;
    use clap::Parser;
    use std::ffi::OsString;

    fn plan(args: &[&str]) -> Job {
        let raw: Vec<OsString> = args.iter().map(OsString::from).collect();
        let norm = argv::normalize(raw).unwrap();
        let cli = Cli::try_parse_from(&norm).unwrap();
        Job::from_cli(cli, norm).unwrap()
    }

    fn plan_err(args: &[&str]) -> String {
        let raw: Vec<OsString> = args.iter().map(OsString::from).collect();
        let norm = argv::normalize(raw).unwrap();
        let cli = Cli::try_parse_from(&norm).unwrap();
        Job::from_cli(cli, norm).unwrap_err().to_string()
    }

    #[test]
    fn reference_command() {
        let job = plan(&[
            "xc",
            "--zstd",
            "-19",
            "-T0",
            "folder",
            "file.tar.zst",
            "--dry-run",
        ]);
        assert_eq!(job.mode, Mode::Create);
        assert_eq!(job.container, Container::Tar);
        assert_eq!(job.codec, Codec::Zstd);
        assert_eq!(job.level, 19);
        assert_eq!(job.threads_requested, 0);
        assert!(job.threads >= 1);
        assert!(job.dry_run);
        match &job.kind {
            Kind::Create { sources, dest } => {
                assert_eq!(sources, &[PathBuf::from("folder")]);
                assert_eq!(dest, &PathBuf::from("file.tar.zst"));
            }
            other => panic!("unexpected kind: {other:?}"),
        }
        let argv: Vec<_> = job
            .normalized_argv
            .iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            argv,
            [
                "xc",
                "--zstd",
                "--level",
                "19",
                "--threads",
                "0",
                "folder",
                "file.tar.zst",
                "--dry-run"
            ]
        );
    }

    #[test]
    fn partial_create_cannot_remove_sources() {
        let error = plan_err(&[
            "xc",
            "--allow-partial",
            "--remove",
            "source",
            "archive.tar.zst",
        ]);
        assert!(error.contains("cannot be used with --remove"), "{error}");
    }

    #[test]
    fn extraction_metadata_groups_are_explicit_and_validated() {
        let job = plan(&[
            "xc",
            "-x",
            "--preserve",
            "ownership",
            "--no-preserve",
            "mode,times",
            "archive.tar",
        ]);
        assert!(!job.metadata.mode);
        assert!(!job.metadata.times);
        assert!(job.metadata.ownership);
        assert!(job.metadata.xattrs);
        assert!(job.metadata.acls);
        assert!(!job.metadata.security);

        let error = plan_err(&["xc", "--preserve", "bogus", "source", "archive.tar"]);
        assert!(error.contains("unknown metadata group"), "{error}");
    }

    #[test]
    fn preserve_all_does_not_enable_security_xattrs() {
        let job = plan(&["xc", "-x", "--preserve", "all", "archive.tar"]);
        assert!(job.metadata.mode);
        assert!(job.metadata.times);
        assert!(job.metadata.ownership);
        assert!(job.metadata.xattrs);
        assert!(job.metadata.acls);
        assert!(!job.metadata.security);

        let job = plan(&["xc", "-x", "--preserve", "all,security", "archive.tar"]);
        assert!(job.metadata.security);
    }

    #[test]
    fn infer_from_dest_extension() {
        let job = plan(&["xc", "folder", "out.tar.zst", "--dry-run"]);
        assert_eq!(job.codec, Codec::Zstd);
        assert_eq!(job.container, Container::Tar);
        assert_eq!(job.level, 3);
    }

    #[test]
    fn mismatch_is_warning_flag_wins() {
        let job = plan(&["xc", "--gzip", "folder", "out.tar.zst", "--dry-run"]);
        assert_eq!(job.codec, Codec::Gzip);
        assert_eq!(job.container, Container::Tar);
        assert!(
            job.warnings
                .iter()
                .any(|w| w.contains("suggests tar.zst") && w.contains("gzip"))
        );
    }

    #[test]
    fn single_positional_suggests_pack() {
        let msg = plan_err(&["xc", "folder"]);
        assert!(msg.contains("xc pack folder"), "{msg}");
    }

    #[test]
    fn dest_as_source_rejected() {
        let msg = plan_err(&["xc", "a", "a"]);
        assert!(msg.contains("also listed as a source"), "{msg}");
    }

    #[test]
    fn self_inclusion_rejected() {
        let msg = plan_err(&["xc", "folder", "folder/out.tar.zst"]);
        assert!(msg.contains("lives inside"), "{msg}");
    }

    #[test]
    fn ultra_required_for_level_20() {
        let msg = plan_err(&["xc", "--zstd", "-20", "f", "o.tar.zst"]);
        assert!(msg.contains("--ultra"), "{msg}");
    }

    #[test]
    fn extreme_is_xz_only() {
        let job = plan(&["xc", "--xz", "-e", "f", "o.xz"]);
        assert!(job.extreme);
        let msg = plan_err(&["xc", "--zstd", "-e", "f", "o.zst"]);
        assert!(msg.contains("--extreme is only valid with xz"), "{msg}");
    }

    #[test]
    fn extraction_conflict_policy_defaults_and_force_is_raw_only() {
        let job = plan(&["xc", "-x", "archive.tar", "out"]);
        assert_eq!(job.conflict_policy, ConflictPolicy::KeepExisting);
        let job = plan(&["xc", "-x", "--overwrite", "archive.tar", "out"]);
        assert_eq!(job.conflict_policy, ConflictPolicy::Overwrite);
        let msg = plan_err(&["xc", "-x", "--force", "archive.tar", "out"]);
        assert!(msg.contains("does not control archive extraction"), "{msg}");
    }

    #[test]
    fn in_place_is_extract_only() {
        let job = plan(&["xc", "-x", "--in-place", "archive.tar", "out"]);
        assert!(job.in_place);
        let msg = plan_err(&["xc", "--in-place", "input", "out.tar"]);
        assert!(
            msg.contains("--in-place is only valid when extracting"),
            "{msg}"
        );
    }

    #[test]
    fn fast_sets_negative_level() {
        let job = plan(&["xc", "--zstd", "--fast", "f", "o.tar.zst"]);
        assert_eq!(job.level, -1);
        let job = plan(&["xc", "--zstd", "--fast=3", "f", "o.tar.zst"]);
        assert_eq!(job.level, -3);
    }

    #[test]
    fn sevenz_and_zstd_rejected_by_clap() {
        let raw: Vec<OsString> = ["xc", "--7z", "--zstd", "p", "p.7z"]
            .iter()
            .map(OsString::from)
            .collect();
        let err = Cli::try_parse_from(&raw).unwrap_err();
        assert!(err.to_string().contains("cannot be used with"));
    }

    #[test]
    fn extract_plan() {
        let job = plan(&["xc", "-x", "backup.tar.zst", "./restore", "--dry-run"]);
        assert_eq!(job.mode, Mode::Extract);
        assert_eq!(job.codec, Codec::Zstd);
        assert_eq!(job.container, Container::Tar);
    }

    #[test]
    fn one_arg_archive_requires_an_explicit_intent() {
        let msg = plan_err(&["xc", "backup.tar.zst", "--dry-run"]);
        assert!(msg.contains("ambiguous one-path invocation"), "{msg}");
        assert!(msg.contains("xc unpack backup.tar.zst"), "{msg}");
        assert!(msg.contains("xc pack backup.tar.zst"), "{msg}");
    }

    #[test]
    fn explicit_create_one_arg_still_errors() {
        let msg = plan_err(&["xc", "-c", "backup.tar.zst"]);
        assert!(msg.contains("missing destination"), "{msg}");
    }
}
