//! xct: the GNU tar command-line compatibility frontend of xc, as a library.
//! The `xct` program in `xc-cli` calls [`run`]. GNU tar is a test oracle, not a runtime backend.
mod catalog;
mod checkpoint;
mod commands;
mod dates;
mod delete;
mod edit_names;
mod exclusions;
mod file_list;
mod filters;
mod hooks;
mod incremental;
mod interactive;
mod labels;
mod listing;
mod names;
mod pipeline;
mod quoting;
mod record;
mod remote;
mod removals;
mod same_order;
mod stdout;
mod tape;
mod transform;
mod volumes;
mod warnings;
use anyhow::{Context, Result, bail, ensure};
use catalog::{Arity, Spec};
use commands::CommandLine;
use exclusions::{DirectoryRules, RuleCounts, TagMode};
use filetime::FileTime;
use filters::{Compression, Legacy};
use interactive::Confirm;
use listing::Listing;
use names::{MatchOptions, Pattern};
use quoting::Quoting;
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::ffi::{CStr, OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufReader, Read, Seek, SeekFrom, Write};
use std::os::fd::AsFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{FileTypeExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use tar::Header;
use warnings::{Warning, Warnings};
use xc_core::codec::Filter;
use xc_core::entry::{
    DestinationError, DirectoryOrder, Entry, Existing, ExtractPolicy, Extractor, Kind, Source,
    SourceFailure, WalkSettings, atime, backup, member_name, source_walk, stripped,
};
use xc_core::mutation;
use xc_core::progress::Progress;
use xc_core::tarball::{
    self, Account, AccountRange, ArchiveName, CreateMetadata, CreateSettings, HoleDetection, Mode,
    NameKind, NameWriting, Pax, Style,
};

#[derive(Debug)]
struct UsageError {
    code: i32,
    message: String,
}

impl std::fmt::Display for UsageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for UsageError {}

fn usage(code: i32, message: impl Into<String>) -> anyhow::Error {
    UsageError {
        code,
        message: message.into(),
    }
    .into()
}

pub fn usage_exit_code(error: &anyhow::Error) -> Option<i32> {
    error.downcast_ref::<UsageError>().map(|error| error.code)
}

pub fn is_archive_output_broken_pipe(error: &anyhow::Error) -> bool {
    error.is::<stdout::BrokenPipe>()
}

fn fatal(message: impl std::fmt::Display) -> anyhow::Error {
    anyhow::anyhow!("{message}\nxct: Error is not recoverable: exiting now")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Action {
    Create,
    List,
    Extract,
    Compare,
    Append,
    Update,
    Delete,
    Concatenate,
    TestLabel,
}

#[derive(Clone)]
struct Operand {
    name: PathBuf,
    directory: PathBuf,
    recursive: bool,
    matching: MatchOptions,
    exclusions: ExclusionScope,
}

#[derive(Clone, Copy, Default)]
struct ExclusionScope {
    patterns: usize,
    rules: RuleCounts,
}

struct UnusedOption {
    spec: &'static Spec,
    value: Option<OsString>,
}

struct Options {
    action: Option<Action>,
    archive: Option<PathBuf>,
    tape_selector: Option<tape::DriveSelector<'static>>,
    index_file: Option<PathBuf>,
    archive_tail: Vec<PathBuf>,
    label: Option<OsString>,
    label_time: u64,
    volumes: volumes::Config,
    directory: PathBuf,
    members: Vec<Operand>,
    exclude: Vec<Pattern>,
    directory_rules: DirectoryRules,
    order: DirectoryOrder,
    one_file_system: bool,
    follow_symlinks: bool,
    check_links: bool,
    remove_files: bool,
    filter: Option<Compression>,
    checkpoint: checkpoint::Config,
    incremental: Option<incremental::Mode>,
    listed_incremental_in_env: bool,
    same_order_in_env: Option<bool>,
    ordered_names: Option<Vec<same_order::Step>>,
    discovering_order: bool,
    level: Option<usize>,
    check_device: bool,
    auto_compress: bool,
    verbose: u8,
    interactive: bool,
    warnings: Warnings,
    record_size: usize,
    read_full_records: bool,
    seek: bool,
    seek_requested: bool,
    block_number: bool,
    style: Style,
    style_explicit: bool,
    legacy_o: bool,
    metadata: CreateMetadata,
    dates: dates::Report,
    newer: Option<dates::Threshold>,
    pax_errors: bool,
    strip: usize,
    transforms: transform::Program,
    show_transformed: bool,
    show_omitted_dirs: bool,
    existing: Option<(Existing, bool)>,
    recursive_unlink: bool,
    keep_directory_symlink: bool,
    delay_directories: bool,
    top_level_option: Option<(Option<OsString>, bool)>,
    absolute_names: Option<bool>,
    top_level: Option<PathBuf>,
    backup_option: Option<Option<OsString>>,
    backup_suffix: Option<OsString>,
    backup: Option<backup::Policy>,
    umask: Option<u32>,
    to_stdout: bool,
    to_command: Option<CommandLine>,
    ignore_command_error: bool,
    preserve: bool,
    preserve_owner: bool,
    touch: bool,
    verify: bool,
    full_time: bool,
    utc: bool,
    ignore_zeros: bool,
    ignore_failed_read: bool,
    unquote: bool,
    in_env: bool,
    env_filter: bool,
    occurrence: usize,
    starting: Option<PathBuf>,
    recursive: bool,
    matching: MatchOptions,
    null: bool,
    verbatim: bool,
    force_local: bool,
    remote: remote::Config,
    quoting: Quoting,
    show: Option<&'static str>,
    stdin_user: Option<&'static str>,
    stdin_archive: bool,
    used_file_list: bool,
    file_lists: HashMap<(u64, u64), String>,
    file_list_source: Option<PathBuf>,
    file_list_errors: bool,
    file_list_notices: Vec<file_list::Notice>,
    unused_options: Vec<UnusedOption>,
    trailing_directories: Vec<(PathBuf, OsString)>,
}

impl Default for Options {
    fn default() -> Self {
        // SAFETY: geteuid has no preconditions. GNU tar preserves ownership and
        // special modes by default when run by the superuser.
        let superuser = unsafe { libc::geteuid() == 0 };
        Self {
            action: None,
            archive: None,
            tape_selector: tape::DriveSelector::from_default(tape::DEFAULT_ARCHIVE),
            index_file: None,
            archive_tail: Vec::new(),
            label: None,
            label_time: 0,
            volumes: volumes::Config::default(),
            directory: PathBuf::from("."),
            members: Vec::new(),
            exclude: Vec::new(),
            directory_rules: DirectoryRules::default(),
            order: DirectoryOrder::Native,
            one_file_system: false,
            follow_symlinks: false,
            check_links: false,
            remove_files: false,
            filter: None,
            checkpoint: checkpoint::Config::default(),
            incremental: None,
            listed_incremental_in_env: false,
            same_order_in_env: None,
            ordered_names: None,
            discovering_order: false,
            level: None,
            check_device: true,
            auto_compress: false,
            verbose: 0,
            interactive: false,
            warnings: Warnings::default(),
            record_size: 20 * 512,
            read_full_records: false,
            seek: true,
            seek_requested: false,
            block_number: false,
            style: Style::Gnu,
            style_explicit: false,
            legacy_o: false,
            metadata: CreateMetadata::default(),
            dates: dates::Report::default(),
            newer: None,
            pax_errors: false,
            strip: 0,
            transforms: transform::Program::default(),
            show_transformed: false,
            show_omitted_dirs: false,
            existing: None,
            recursive_unlink: false,
            keep_directory_symlink: false,
            delay_directories: false,
            top_level_option: None,
            absolute_names: None,
            top_level: None,
            backup_option: None,
            backup_suffix: None,
            backup: None,
            umask: None,
            to_stdout: false,
            to_command: None,
            ignore_command_error: false,
            preserve: superuser,
            preserve_owner: superuser,
            touch: false,
            verify: false,
            full_time: false,
            utc: false,
            ignore_zeros: false,
            ignore_failed_read: false,
            unquote: true,
            in_env: false,
            env_filter: false,
            occurrence: 0,
            starting: None,
            recursive: true,
            matching: MatchOptions::default(),
            null: false,
            verbatim: false,
            force_local: false,
            remote: remote::Config::default(),
            quoting: Quoting::default(),
            show: None,
            stdin_user: None,
            stdin_archive: false,
            used_file_list: false,
            file_lists: HashMap::new(),
            file_list_source: None,
            file_list_errors: false,
            file_list_notices: Vec::new(),
            unused_options: Vec::new(),
            trailing_directories: Vec::new(),
        }
    }
}

const HELP: &str = "Usage: xct [OPTION...] [FILE]...
GNU tar compatibility preview. Supports old-style, short, and long options.

  -c, --create          Create a tar archive
  -t, --list            List members
  -x, --extract, --get  Extract members
  -d, --diff, --compare Compare archive members with files on disk
  -r, --append          Append files to an uncompressed archive
  -u, --update          Append new and changed files
  -A, --concatenate     Append entire uncompressed tar archives
      --delete          Remove members from an uncompressed archive
      --test-label      Print or match the first volume label
  -f, --file=ARCHIVE    Name an archive, or use - for stdin/stdout
  -V, --label=LABEL     Write or check an archive label
  -M, --multi-volume    Use multiple named archive volumes
      --restrict       Disable the subshell at the volume-change prompt
      --rsh-command=PROGRAM  Transport for [USER@]HOST:ARCHIVE
      --rmt-command=COMMAND  Remote archive server command
      --force-local    Treat colons in archive paths as local
  -L, --tape-length=SIZE  Rotate after SIZE KiB (or use a size suffix)
  -F, --info-script=COMMAND  Run a command when the volume list wraps
  -C, --directory=DIR   Change directory for following operands
  -T, --files-from=FILE Read file names; --null allows NUL-separated names
  -s, --same-order     Match file operands in archive order (also --preserve-order)
      --warning=KEYWORD Enable or suppress a warning category
      --index-file=FILE Write member listings and reports to FILE
  -w, --interactive     Ask before adding or extracting a member
  -N, --newer=DATE      Select files modified or changed at or after DATE
      --newer-mtime=DATE  Select files modified at or after DATE
      --mtime=DATE      Set member modification times when writing
      --remove-files   Remove sources after storing them in the archive
  -z, --gzip            gzip filter
  -j, --bzip2           bzip2 filter
  -J, --xz              xz filter
      --zstd            Zstandard filter
  -a, --auto-compress   Use the archive suffix when creating
  -I, --use-compress-program=COMMAND  Use an external filter
      --checkpoint[=N]  Report record checkpoints
      --checkpoint-action=ACTION     Add an action at each checkpoint
      --totals          Print archive byte totals
  -g, --listed-incremental=FILE  Create or restore incremental backups
  -G, --incremental     Create a full incremental-format archive or restore a backup
      --level=0         Start a new backup series
  -v, --verbose         List files processed
  -R, --block-number    Report 512-byte archive block positions
  -n, --seek            Allow skipping payload on seekable archive input
      --no-seek         Read skipped payload sequentially
  -O, --to-stdout       Extract payloads to stdout
      --to-command=COMMAND  Send each extracted file to the command
  -k, --keep-old-files  Report existing files without replacing them
      --skip-old-files  Skip existing files without error
      --keep-newer-files  Keep local files at least as new as the archive
      --one-top-level[=DIR]  Extract into a dedicated directory
      --backup[=CONTROL]  Back up existing files before replacement
  -W, --verify          Verify an uncompressed archive after writing
      --exclude=GLOB    Skip matching members
      --exclude-vcs    Skip version-control directories and files
      --exclude-caches[-all|-under]  Skip tagged caches
      --sort=ORDER     Directory order: none, name or inode
      --one-file-system  Do not descend across filesystem boundaries
  -h, --dereference    Archive symbolic-link targets
      --hard-dereference  Store regular hardlinks as separate files
  -P, --absolute-names  Preserve absolute paths and parent components
      --strip-components=N
      --transform=EXPR   Rewrite member and link names with a sed expression
      --show-transformed-names  Display effective member names
      --quoting-style=STYLE  Select literal, shell, shell-always,
                             shell-escape, shell-escape-always, c,
                             c-maybe, escape, locale, or clocale
      --quote-chars=STRING, --no-quote-chars=STRING
                             Add or remove characters quoted in listings
      --xattrs, --acls   Preserve Linux attributes and POSIX ACLs
      --selinux         Preserve SELinux file contexts in POSIX/PAX archives
  -S, --sparse          Preserve holes in GNU or POSIX/PAX archives
      --owner-map=FILE, --group-map=FILE  Rewrite ownership in new members
      --pax-option=LIST  Write or override POSIX extended metadata
      --mode=MODE       Store an octal or symbolic permission mode
      --atime-preserve[=METHOD]
                         Preserve source access times using replace or system
      --same-owner      Restore the archive user and group
  -m, --touch           Do not restore modification times
      --format=gnu|oldgnu|ustar|posix|v7
  -o                         Use v7 on create, skip ownership restoration on extract
      --show-snapshot-field-ranges
                             Print numeric bounds for incremental snapshots
      --help            Show this help
      --version         Show the xct version
";

impl Options {
    fn parse(args: Vec<OsString>, env: Option<&OsStr>) -> Result<Self> {
        let mut state = Self::default();
        let defaults = if let Some(env) = env {
            // TAR_OPTIONS expands shell-style quotes and backslashes, not commands.
            let words = shlex::bytes::split(env.as_bytes()).context("cannot split TAR_OPTIONS")?;
            words.into_iter().map(OsString::from_vec).collect()
        } else {
            VecDeque::new()
        };
        // -s can follow -T, or come from TAR_OPTIONS. Discover the mode without
        // opening a list first. An index report keeps the eager path so we
        // can identify all input inodes before opening it for writing.
        let mut discovery = Self {
            discovering_order: true,
            ..Self::default()
        };
        let discovered = discovery
            .parse_invocation(defaults.clone(), args.clone())
            .is_ok()
            && discovery.show.is_none();
        if discovered
            && matches!(
                discovery.action,
                Some(Action::List | Action::Extract | Action::Compare | Action::TestLabel)
            )
        {
            state.stdin_archive = discovery.archive.as_ref().map_or_else(
                || std::env::var_os("TAPE").as_deref() == Some(OsStr::new("-")),
                |archive| archive == Path::new("-"),
            );
        }
        if discovered
            && discovery.index_file.is_none()
            && discovery.same_order_in_env.is_some()
            && (matches!(
                discovery.action,
                Some(Action::List | Action::Extract | Action::Compare)
            ) || discovery.same_order_in_env == Some(false))
            && !(discovery.same_order_in_env == Some(true)
                && matches!(discovery.incremental, Some(incremental::Mode::Listed(_)))
                && !discovery.listed_incremental_in_env)
        {
            state.ordered_names = Some(Vec::new());
        }
        state.parse_invocation(defaults, args)?;
        Ok(state)
    }

    fn parse_invocation(
        &mut self,
        defaults: VecDeque<OsString>,
        args: Vec<OsString>,
    ) -> Result<()> {
        self.in_env = true;
        self.parse_words(defaults, false).map_err(|error| {
            if error.is::<UsageError>() {
                // The error already carries a GNU-style diagnostic and hint.
                error
            } else {
                error.context("TAR_OPTIONS")
            }
        })?;
        self.in_env = false;
        if self.show.is_none() {
            self.parse_words(VecDeque::from(args), true)?;
        }
        Ok(())
    }

    fn parse_words(&mut self, mut args: VecDeque<OsString>, old_style: bool) -> Result<()> {
        if old_style
            && args
                .front()
                .is_some_and(|s| !s.as_bytes().starts_with(b"-"))
        {
            let first = args.pop_front().unwrap();
            let first = first.to_str().context("invalid old-style option")?;
            for ch in first.chars() {
                let spec = catalog::short(ch)?;
                let value = if self.option_arity(spec) == Arity::Required {
                    Some(args.pop_front().ok_or_else(|| {
                        usage(2, format!("Old option '{ch}' requires an argument."))
                    })?)
                } else {
                    None
                };
                self.apply_option(spec, &format!("-{ch}"), value)?;
                if self.show.is_some() {
                    return Ok(());
                }
            }
        }
        let mut operands_only = false;
        while let Some(arg) = args.pop_front() {
            let bytes = arg.as_bytes();
            if !operands_only && bytes == b"--" {
                operands_only = true;
            } else if !operands_only && bytes.starts_with(b"--") {
                let (key, value) = bytes[2..].split_once_byte(b'=');
                let key = std::str::from_utf8(key).context("invalid option name")?;
                let spec = catalog::long(key)?;
                let value = value.map(|v| OsString::from_vec(v.to_vec()));
                let value = match spec.arity {
                    Arity::Required => {
                        Some(value.or_else(|| args.pop_front()).ok_or_else(|| {
                            usage(64, format!("option '--{key}' requires an argument"))
                        })?)
                    }
                    Arity::None => {
                        if value.is_some() {
                            return Err(usage(
                                64,
                                format!("option '--{key}' doesn't allow an argument"),
                            ));
                        }
                        None
                    }
                    Arity::Optional => value,
                };
                self.apply_option(spec, &format!("--{key}"), value)?;
            } else if !operands_only && bytes.starts_with(b"-") && bytes.len() > 1 {
                for (offset, ch) in bytes[1..].iter().copied().map(char::from).enumerate() {
                    let spec = catalog::short(ch)?;
                    let rest = &bytes[offset + 2..];
                    let mut value = (!rest.is_empty()).then(|| OsString::from_vec(rest.to_vec()));
                    match self.option_arity(spec) {
                        Arity::None => self.apply_option(spec, &format!("-{ch}"), None)?,
                        Arity::Required => {
                            value = value.or_else(|| args.pop_front());
                            if value.is_none() {
                                return Err(usage(
                                    64,
                                    format!("option requires an argument -- '{ch}'"),
                                ));
                            }
                            self.apply_option(spec, &format!("-{ch}"), value)?;
                            break;
                        }
                        Arity::Optional => {
                            self.apply_option(spec, &format!("-{ch}"), value)?;
                            break;
                        }
                    }
                    if self.show.is_some() {
                        return Ok(());
                    }
                }
            } else {
                ensure!(!self.in_env, "non-option arguments in TAR_OPTIONS");
                self.operand(arg.as_bytes(), false);
            }
            if self.show.is_some() {
                break;
            }
        }
        Ok(())
    }

    fn option_arity(&self, spec: &Spec) -> Arity {
        if self.tape_selector.is_some() && matches!(spec.short, Some('0'..='7')) {
            Arity::Required
        } else {
            spec.arity
        }
    }

    fn apply_option(
        &mut self,
        spec: &'static Spec,
        spelling: &str,
        value: Option<OsString>,
    ) -> Result<()> {
        ensure!(
            !spec.pending,
            "option '{spelling}' is recognized but not implemented ({})",
            spec.owner
        );
        if self.discovering_order
            && !matches!(
                spec.short,
                Some('?' | 'A' | 'c' | 'd' | 'f' | 'g' | 'r' | 's' | 't' | 'u' | 'x')
            )
            && !matches!(
                spec.key,
                "delete"
                    | "index-file"
                    | "show-defaults"
                    | "show-snapshot-field-ranges"
                    | "test-label"
                    | "usage"
                    | "version"
            )
        {
            return Ok(());
        }
        if let Some(steps) = self.ordered_names.as_mut() {
            if same_order::positional(spec) {
                if spec.short == Some('T') {
                    self.used_file_list = true;
                    steps.push(same_order::Step::Option(spec, value));
                    return Ok(());
                }
                steps.push(same_order::Step::Option(spec, value.clone()));
            }
        }
        if self.ordered_names.is_none()
            && file_list::selection_option(spec)
            && !matches!(spec.key, "files-from" | "add-file")
        {
            if let Some(name) = value.as_ref().filter(|_| spec.key == "directory") {
                self.trailing_directories
                    .push((self.directory.join(name), name.clone()));
            }
            self.unused_options.push(UnusedOption {
                spec,
                value: value.clone(),
            });
        }
        if let Some(short) = spec.short {
            self.short(short, value)
        } else {
            self.long(spec.key, value)
        }
    }

    fn operand(&mut self, bytes: &[u8], literal: bool) {
        if self.discovering_order {
            return;
        }
        if let Some(steps) = self.ordered_names.as_mut() {
            steps.push(same_order::Step::Name(OsString::from_vec(bytes.to_vec())));
            return;
        }
        let name = if self.unquote && !literal {
            unquote(bytes)
        } else {
            Cow::Borrowed(bytes)
        };
        self.unused_options.clear();
        self.trailing_directories.clear();
        self.members.push(Operand {
            name: PathBuf::from(OsStr::from_bytes(&name)),
            directory: self.directory.clone(),
            recursive: self.recursive,
            matching: self.matching,
            exclusions: self.exclusion_scope(),
        });
    }

    fn action(&mut self, action: Action) -> Result<()> {
        if self.action.is_some_and(|current| {
            current != action && (current == Action::TestLabel || action == Action::TestLabel)
        }) {
            return Err(usage(
                2,
                "You may not specify more than one '-Acdtrux', '--delete' or  '--test-label' option",
            ));
        }
        ensure!(
            self.action.is_none_or(|current| current == action),
            "conflicting operation modes"
        );
        self.action = Some(action);
        if action == Action::List {
            self.verbose = self.verbose.saturating_add(1);
        }
        Ok(())
    }

    fn set_filter(&mut self, filter: Compression) -> Result<()> {
        if !self.in_env
            && !self.env_filter
            && self
                .filter
                .as_ref()
                .is_some_and(|current| current.program() != filter.program())
        {
            return Err(usage(2, "Conflicting compression options"));
        }
        self.filter = Some(filter);
        self.env_filter = self.in_env;
        Ok(())
    }

    fn create_filter(&self, archive: &Path) -> Compression {
        (self.auto_compress && archive != Path::new("-"))
            .then(|| Compression::from_suffix(archive))
            .flatten()
            .or_else(|| self.filter.clone())
            .unwrap_or(Compression::NONE)
    }

    fn set_existing(&mut self, policy: Existing) -> Result<()> {
        if let Some((previous, in_env)) = self.existing {
            if in_env == self.in_env && previous != policy {
                return Err(usage(
                    2,
                    format!(
                        "'{}' cannot be used with '{}'",
                        policy.flag(),
                        previous.flag()
                    ),
                ));
            }
        }
        self.existing = Some((policy, self.in_env));
        Ok(())
    }

    fn extract_policy(&self) -> ExtractPolicy {
        ExtractPolicy {
            existing: if self.recursive_unlink {
                Existing::UnlinkFirst
            } else {
                self.existing
                    .map_or(Existing::Replace, |(existing, _)| existing)
            },
            gnu: true,
            absolute_names: self.absolute_names.is_some(),
            recursive_unlink: self.recursive_unlink,
            keep_directory_symlink: self.keep_directory_symlink,
            delay_directories: self.delay_directories || self.incremental.is_some(),
            top_level: self.top_level.clone(),
            backup: self.backup.clone(),
            umask: self.umask,
            preserve_permissions: self.preserve,
            special_permissions: self.preserve,
            restore_times: !self.touch,
            report_timestamp: if self.warnings.enabled(Warning::Timestamp) {
                Some(if self.utc {
                    dates::report_timestamp::<true>
                } else {
                    dates::report_timestamp::<false>
                })
            } else {
                None
            },
            report_xattr_write: self.warnings.enabled(Warning::XattrWrite),
            strip: 0, // xct applies strip after name transformations while decoding.
        }
    }

    fn set_newer(&mut self, date: &OsStr, ctime: bool) -> Result<()> {
        if self.newer.is_some() {
            return Err(usage(2, "More than one threshold date"));
        }
        let option = if ctime {
            "--after-date"
        } else {
            "--newer-mtime"
        };
        let time = self
            .dates
            .resolve(option, date, dates::MIN_TIME, self.utc)?
            .unwrap_or(dates::MIN_TIME);
        self.newer = Some(dates::Threshold {
            time,
            ctime,
            in_env: self.in_env,
        });
        Ok(())
    }

    fn add_archive(&mut self, path: PathBuf) {
        if self.archive.is_none() {
            self.archive = Some(path);
        } else {
            self.archive_tail.push(path);
        }
    }

    fn short(&mut self, ch: char, arg: Option<OsString>) -> Result<()> {
        match ch {
            '?' => self.show = Some("help"),
            '0'..='9' => self.add_archive(tape::archive(self.tape_selector, ch, arg.as_deref())?),
            'A' => self.action(Action::Concatenate)?,
            'B' => self.read_full_records = true,
            'a' => self.auto_compress = true,
            'b' => self.record_size = record::blocking_factor(arg.as_deref().unwrap())?,
            'c' => self.action(Action::Create)?,
            'C' => self.directory.push(arg.unwrap()),
            'd' => self.action(Action::Compare)?,
            'f' => self.add_archive(PathBuf::from(arg.unwrap())),
            'F' => {
                self.volumes.command = Some(CommandLine(arg.unwrap()));
                self.volumes.active = true;
            }
            'g' => {
                self.listed_incremental_in_env = self.in_env;
                self.incremental = Some(incremental::Mode::Listed(PathBuf::from(arg.unwrap())));
            }
            'G' => {
                if self.incremental.is_none() {
                    self.incremental = Some(incremental::Mode::Standalone);
                }
            }
            'h' => self.follow_symlinks = true,
            'H' => {
                self.style_explicit = true;
                self.style = match arg.as_deref().and_then(OsStr::to_str) {
                    Some("gnu" | "oldgnu") => Style::Gnu,
                    Some("ustar") => Style::Ustar,
                    Some("posix" | "pax") => Style::Pax,
                    Some("v7") => Style::V7,
                    _ => bail!("unknown archive format"),
                }
            }
            'i' => self.ignore_zeros = true,
            'n' => {
                self.seek = true;
                self.seek_requested = true;
            }
            'R' => self.block_number = true,
            'V' => self.label = arg,
            'I' => self.set_filter(Compression::Command(CommandLine(arg.unwrap())))?,
            'j' => self.set_filter(Compression::Native(Filter::Bzip2))?,
            'J' => self.set_filter(Compression::Native(Filter::Xz))?,
            'k' => self.set_existing(Existing::KeepOld)?,
            'U' => self.set_existing(Existing::UnlinkFirst)?,
            'K' => self.starting = arg.map(PathBuf::from),
            'L' => {
                self.volumes.length = record::tape_length(arg.as_deref().unwrap())?;
                self.volumes.active = true;
            }
            'l' => self.check_links = true,
            'M' => self.volumes.active = true,
            'm' => self.touch = true,
            'N' => self.set_newer(arg.as_deref().unwrap(), true)?,
            'o' => self.legacy_o = true,
            'O' => self.to_stdout = true,
            'p' => self.preserve = true,
            'r' => self.action(Action::Append)?,
            'P' => self.absolute_names = Some(self.in_env),
            's' => self.same_order_in_env = Some(self.in_env),
            'S' => self.metadata.sparse.enabled = true,
            't' => self.action(Action::List)?,
            'T' => self.file_list(&PathBuf::from(arg.unwrap()))?,
            'u' => self.action(Action::Update)?,
            'v' => {
                self.verbose = self.verbose.saturating_add(1);
                self.warnings.verbose();
            }
            'W' => self.verify = true,
            'w' => self.interactive = true,
            'x' => self.action(Action::Extract)?,
            'X' => {
                let file = PathBuf::from(arg.unwrap());
                let bytes = if file == Path::new("-") {
                    self.claim_list_stdin("-X")?;
                    let mut bytes = Vec::new();
                    io::stdin().lock().read_to_end(&mut bytes)?;
                    bytes
                } else {
                    fs::read(&file).with_context(|| format!("reading {}", file.display()))?
                };
                for pattern in names::ignore_lines(&bytes) {
                    self.add_exclude(pattern)?;
                }
            }
            'z' => self.set_filter(Compression::Native(Filter::Gzip))?,
            'Z' => self.set_filter(Compression::Legacy(Legacy::Compress))?,
            _ => bail!("option '-{ch}' has no implementation"),
        }
        Ok(())
    }

    fn long(&mut self, key: &str, value: Option<OsString>) -> Result<()> {
        match key {
            "atime-preserve" => {
                let method = value.as_deref().unwrap_or(OsStr::new("replace"));
                let bytes = method.as_bytes();
                self.metadata.atime.mode = if !bytes.is_empty() && b"replace".starts_with(bytes) {
                    atime::Mode::Replace
                } else if !bytes.is_empty() && b"system".starts_with(bytes) {
                    if !atime::SYSTEM_SUPPORTED {
                        return Err(fatal(
                            "--atime-preserve='system' is not supported on this platform",
                        ));
                    }
                    atime::Mode::System
                } else {
                    let reason = if bytes.is_empty() {
                        "ambiguous"
                    } else {
                        "invalid"
                    };
                    bail!(
                        "{reason} argument '{}' for '--atime-preserve'\nValid arguments are:\n  - 'replace'\n  - 'system'",
                        method.to_string_lossy()
                    );
                };
            }
            "acls" => {
                self.metadata.attributes.acls = true;
                self.style = Style::Pax;
            }
            "add-file" => self.operand(value.unwrap().as_bytes(), false),
            "checkpoint" => self.checkpoint.interval(value.as_deref())?,
            "checkpoint-action" => self.checkpoint.action(value.as_deref().unwrap())?,
            "check-device" => self.check_device = true,
            "no-check-device" => self.check_device = false,
            "level" => self.level = Some(number(value.as_deref())?),
            "volno-file" => self.volumes.number_file = value.map(PathBuf::from),
            "totals" => self.checkpoint.totals(value.as_deref())?,
            "clamp-mtime" => self.metadata.clamp = true,
            "delete" => self.action(Action::Delete)?,
            "exclude" => self.add_exclude(value.as_deref().unwrap().as_bytes())?,
            "exclude-backups" => self
                .exclude
                .extend(exclusions::builtins(exclusions::BACKUPS, true)?),
            "exclude-vcs" => self
                .exclude
                .extend(exclusions::builtins(exclusions::VCS, false)?),
            "exclude-vcs-ignores" => self.directory_rules.add_vcs_ignores(),
            "exclude-ignore" | "exclude-ignore-recursive" => {
                self.directory_rules.ignore(PathBuf::from(value.unwrap()))?;
            }
            "exclude-tag" | "exclude-tag-all" | "exclude-tag-under" => {
                let mode = match key {
                    "exclude-tag-all" => TagMode::DropTree,
                    "exclude-tag-under" => TagMode::KeepDirectory,
                    _ => TagMode::KeepTag,
                };
                self.directory_rules
                    .tag(PathBuf::from(value.unwrap()), mode, false)?;
            }
            "exclude-caches" | "exclude-caches-all" | "exclude-caches-under" => {
                let mode = match key {
                    "exclude-caches-all" => TagMode::DropTree,
                    "exclude-caches-under" => TagMode::KeepDirectory,
                    _ => TagMode::KeepTag,
                };
                self.directory_rules.add_cache(mode)?;
            }
            "anchored" => self.matching.anchored = Some(true),
            "no-anchored" => self.matching.anchored = Some(false),
            "ignore-case" => self.matching.ignore_case = true,
            "no-ignore-case" => self.matching.ignore_case = false,
            "wildcards-match-slash" => self.matching.no_match_slash = false,
            "no-wildcards-match-slash" => self.matching.no_match_slash = true,
            "one-file-system" => self.one_file_system = true,
            "hard-dereference" => self.metadata.hard_dereference = true,
            "sort" => {
                let value = value.as_deref().and_then(OsStr::to_str).unwrap_or("");
                self.order = match value {
                    "none" => DirectoryOrder::Native,
                    "name" => DirectoryOrder::Name,
                    "inode" => DirectoryOrder::Inode,
                    _ => bail!(
                        "invalid directory sort order '{value}' (expected none, name or inode)"
                    ),
                }
            }
            "force-local" => self.force_local = true,
            "full-time" => self.full_time = true,
            "group" => {
                self.metadata.group = Some(
                    Account::parse(
                        value.as_deref().unwrap(),
                        NameKind::Group,
                        self.metadata.group.as_ref(),
                    )
                    .map_err(fatal)?,
                )
            }
            "group-map" => self
                .metadata
                .group_map
                .read(
                    Path::new(value.as_deref().unwrap()),
                    NameKind::Group,
                    |message| eprintln!("xct: {message}"),
                )
                .map_err(fatal)?,
            "hole-detection" => {
                self.metadata.sparse.enabled = true;
                self.metadata.sparse.detection = match value.as_deref().and_then(OsStr::to_str) {
                    Some("raw") => HoleDetection::Raw,
                    Some("seek") => HoleDetection::Seek,
                    _ => bail!("invalid hole detection method; use seek or raw"),
                };
            }
            "ignore-command-error" => self.ignore_command_error = true,
            "no-ignore-command-error" => self.ignore_command_error = false,
            "to-command" => self.to_command = Some(CommandLine(value.unwrap())),
            "ignore-failed-read" => self.ignore_failed_read = true,
            "index-file" => self.index_file = value.map(PathBuf::from),
            "mode" => {
                self.metadata.mode = Some(
                    Mode::parse(value.as_deref().unwrap())
                        .ok_or_else(|| fatal("Invalid mode given on option"))?,
                );
            }
            "test-label" => self.action(Action::TestLabel)?,
            "remove-files" => self.remove_files = true,
            "mtime" => {
                let fallback = self.metadata.time.unwrap_or(dates::MIN_TIME);
                let time = self
                    .dates
                    .resolve("--mtime", value.as_deref().unwrap(), fallback, self.utc)?
                    .unwrap_or_else(|| FileTime::from_unix_time(fallback.unix_seconds(), 0));
                self.metadata.time = Some(time);
            }
            "newer-mtime" => self.set_newer(value.as_deref().unwrap(), false)?,
            "no-acls" => self.metadata.attributes.acls = false,
            "no-selinux" => self.metadata.attributes.selinux = false,
            "no-auto-compress" => self.auto_compress = false,
            "no-null" => {
                self.null = false;
                self.verbatim = false;
            }
            "no-unquote" => self.unquote = false,
            "no-recursion" => self.recursive = false,
            "no-seek" => self.seek = false,
            "no-same-owner" => self.preserve_owner = false,
            "no-same-permissions" => self.preserve = false,
            "no-verbatim-files-from" => self.verbatim = false,
            "no-wildcards" => self.matching.wildcards = Some(false),
            "null" => {
                self.null = true;
                self.verbatim = true;
            }
            "no-xattrs" => self.metadata.attributes.xattrs = false,
            "numeric-owner" => self.metadata.numeric_owner = true,
            "occurrence" => {
                self.occurrence = if value.is_some() {
                    number(value.as_deref())?
                } else {
                    1
                };
            }
            "old-archive" => {
                self.style_explicit = true;
                self.style = Style::V7;
            }
            "overwrite" => self.set_existing(Existing::Overwrite)?,
            "overwrite-dir" => self.set_existing(Existing::Replace)?,
            "no-overwrite-dir" => self.set_existing(Existing::NoOverwriteDir)?,
            "skip-old-files" => self.set_existing(Existing::SkipOld)?,
            "keep-newer-files" => self.set_existing(Existing::KeepNewer)?,
            "recursive-unlink" => self.recursive_unlink = true,
            "keep-directory-symlink" => self.keep_directory_symlink = true,
            "delay-directory-restore" => self.delay_directories = true,
            "no-delay-directory-restore" => self.delay_directories = false,
            "one-top-level" => self.top_level_option = Some((value, self.in_env)),
            "absolute-names" => self.absolute_names = Some(self.in_env),
            "backup" => self.backup_option = Some(value),
            "suffix" => {
                self.backup_suffix = value;
                self.backup_option.get_or_insert(None);
            }

            "owner" => {
                self.metadata.owner = Some(
                    Account::parse(
                        value.as_deref().unwrap(),
                        NameKind::User,
                        self.metadata.owner.as_ref(),
                    )
                    .map_err(fatal)?,
                )
            }
            "owner-map" => self
                .metadata
                .owner_map
                .read(
                    Path::new(value.as_deref().unwrap()),
                    NameKind::User,
                    |message| eprintln!("xct: {message}"),
                )
                .map_err(fatal)?,
            "posix" => {
                self.style_explicit = true;
                self.style = Style::Pax;
            }
            "pax-option" => {
                let errors = self
                    .metadata
                    .pax
                    .add(value.as_deref().unwrap(), |date| {
                        self.dates
                            .resolve("--pax-option", date, FileTime::zero(), self.utc)
                            .map_err(Into::into)
                    })
                    .map_err(|error| usage(2, error.to_string()))?;
                for _ in 0..errors {
                    eprintln!("xct: Time stamp is out of allowed range");
                }
                self.pax_errors |= errors != 0;
            }
            "same-owner" => self.preserve_owner = true,
            "quoting-style" => self.quoting.set_style(value.as_deref().unwrap())?,
            "quote-chars" | "no-quote-chars" => self
                .quoting
                .set_extra(value.as_deref().unwrap(), key == "quote-chars"),
            "record-size" => self.record_size = record::record_size(value.as_deref().unwrap())?,
            "recursion" => self.recursive = true,
            "restrict" => self.volumes.restrict = true,
            "rmt-command" => self.remote.server = value,
            "rsh-command" => self.remote.shell = value,
            "show-defaults" => self.show = Some("defaults"),
            "show-snapshot-field-ranges" => self.show = Some("snapshot-ranges"),
            "sparse-version" => {
                let value = value
                    .as_deref()
                    .and_then(OsStr::to_str)
                    .context("invalid sparse version")?;
                let (major, minor) = value.split_once('.').unwrap_or((value, "0"));
                self.metadata.sparse.version = Some((major.parse()?, minor.parse()?));
                self.metadata.sparse.enabled = true;
            }
            "strip-components" => self.strip = strip_count(value.as_deref().unwrap())?,
            "show-transformed-names" => self.show_transformed = true,
            "show-omitted-dirs" => self.show_omitted_dirs = true,
            "transform" => self
                .transforms
                .add(value.as_deref().unwrap())
                .map_err(|error| usage(2, error.to_string()))?,
            "verbatim-files-from" => self.verbatim = true,
            "usage" => self.show = Some("usage"),
            "unquote" => self.unquote = true,
            "utc" => self.utc = true,
            "version" => self.show = Some("version"),
            "selinux" => {
                self.metadata.attributes.selinux = true;
                self.style = Style::Pax;
            }
            "warning" => self.warnings.set(value.as_deref().unwrap())?,
            "wildcards" => self.matching.wildcards = Some(true),
            "xattrs" => {
                self.metadata.attributes.xattrs = true;
                self.style = Style::Pax;
            }
            "xattrs-include" | "xattrs-exclude" => {
                self.metadata
                    .attributes
                    .mask(value.as_deref().unwrap(), key == "xattrs-include")?;
                self.style = Style::Pax;
            }
            "lzip" => self.set_filter(Compression::Legacy(Legacy::Lzip))?,
            "lzma" => self.set_filter(Compression::Legacy(Legacy::Lzma))?,
            "lzop" => self.set_filter(Compression::Legacy(Legacy::Lzop))?,
            "zstd" => self.set_filter(Compression::Native(Filter::Zstd))?,
            _ => bail!("option '--{key}' has no implementation"),
        }
        Ok(())
    }

    fn claim_list_stdin(&mut self, flag: &'static str) -> Result<()> {
        if let Some(previous) = self
            .stdin_user
            .or_else(|| (flag == "-T" && self.stdin_archive).then_some("-f"))
        {
            return Err(usage(
                2,
                format!("Options '{previous}' and '{flag}' both want standard input"),
            ));
        }
        self.stdin_user = Some(flag);
        Ok(())
    }

    fn file_list(&mut self, file: &Path) -> Result<()> {
        self.used_file_list = true;
        let origin = self.file_list_source.as_ref().map_or_else(
            || "command line".to_owned(),
            |path| path.display().to_string(),
        );
        let Some(mut list) = file_list::Records::open(self, file.to_owned(), &origin, true)? else {
            self.unused_options.clear();
            return Ok(());
        };
        while let Some(record) = list.next(self, true)? {
            if record.is_empty() {
                continue;
            }
            let record = file_list::name(&record, list.literal, self.unquote);
            let option = record.trim_ascii_start();
            if !list.literal && option.starts_with(b"-") {
                let previous = self.file_list_source.replace(file.to_owned());
                let mut steps = Vec::new();
                let parsed = file_list::directive(option, |spec, value| {
                    steps.push((spec, value));
                    Ok(())
                });
                if matches!(&parsed, Ok(false)) {
                    file_list::notice(
                        self,
                        file_list::Notice::Unrecognized(file.to_owned(), list.line),
                        true,
                    );
                }
                parsed?;
                for (spec, value) in steps {
                    self.apply_option(spec, spec.key, value)?;
                }
                self.file_list_source = previous;
            } else {
                self.operand(&record, true);
            }
        }
        // Consuming a list uses the options before it, even if it is
        // empty or its last line is itself a selection directive. A
        // pending -C still changes directory even when no names follow.
        self.unused_options.clear();
        Ok(())
    }

    fn check_unused_directories(&self) -> Result<()> {
        for (path, arg) in &self.trailing_directories {
            let arg = Path::new(arg);
            let metadata = fs::metadata(path).map_err(|error| listing::open_error(arg, error))?;
            if !metadata.is_dir() {
                return Err(listing::open_error(
                    arg,
                    io::Error::from_raw_os_error(libc::ENOTDIR),
                ));
            }
        }
        Ok(())
    }

    fn report_unused_options(&self) -> Result<bool> {
        if self.unused_options.is_empty() {
            return Ok(false);
        }
        let mut err = io::stderr().lock();
        writeln!(
            err,
            "xct: The following options were used after non-option arguments.  These options are positional and affect only arguments that follow them.  Please, rearrange them properly."
        )?;
        let quote = Quoting::default();
        for option in &self.unused_options {
            if option.spec.key == "directory" {
                write!(err, "xct: -C")?;
            } else {
                write!(err, "xct: --{}", option.spec.key)?;
            }
            if let Some(arg) = &option.value {
                write!(err, " ")?;
                quote.prompt_path(&mut err, Path::new(arg))?;
            }
            writeln!(err, " has no effect")?;
        }
        Ok(true)
    }

    fn add_exclude(&mut self, bytes: &[u8]) -> Result<()> {
        self.exclude.push(Pattern::new(
            bytes,
            self.matching.resolve(true, self.recursive),
        )?);
        Ok(())
    }

    fn excluded(&self, path: &Path) -> bool {
        names::excluded(&self.exclude, names::member_bytes(path))
    }

    fn exclusion_scope(&self) -> ExclusionScope {
        ExclusionScope {
            patterns: self.exclude.len(),
            rules: self.directory_rules.counts(),
        }
    }

    fn uses_operand_scope(&self) -> bool {
        self.action == Some(Action::Create) && self.incremental.is_none()
    }

    fn write_scope(&self, operand: &Operand) -> ExclusionScope {
        if self.uses_operand_scope() {
            operand.exclusions
        } else {
            self.exclusion_scope()
        }
    }

    fn write_recursive(&self, operand: &Operand) -> bool {
        if self.uses_operand_scope() {
            operand.recursive
        } else {
            self.recursive
        }
    }

    fn walk_operand<'a>(
        &'a self,
        operand: &'a Operand,
        member: PathBuf,
        outputs: &'a [&'a Path],
        archive_inode: Option<(u64, u64)>,
        depth_limit: usize,
        mode: WalkMode<'a>,
    ) -> impl Iterator<Item = Result<Source>> + 'a {
        let quiet = matches!(mode, WalkMode::CheckOutput);
        let scope = self.write_scope(operand);
        let mut filter = exclusions::WalkFilter::new(
            &self.exclude[..scope.patterns],
            self.directory_rules.view(scope.rules),
            operand.name.is_absolute(),
            !quiet && self.verbose > 0 && self.warnings.enabled(Warning::Cachedir),
            self.metadata.atime.mode,
            self.follow_symlinks,
        );
        source_walk(
            [(operand.directory.join(&operand.name), member)],
            outputs,
            WalkSettings {
                depth_limit,
                order: self.order,
                one_file_system: self.one_file_system,
                report_mounts: !quiet && self.verbose > 0 && self.warnings.enabled(Warning::Xdev),
                report_output: !quiet && self.warnings.enabled(Warning::IgnoreArchive),
                archive_inode,
                follow_symlinks: self.follow_symlinks,
                directory_atime: if self.incremental.is_some() {
                    self.metadata.atime.mode.incremental_directories()
                } else {
                    self.metadata.atime.mode
                },
            },
            move |event| {
                if event.directory
                    && depth_limit == 1
                    && self.incremental.is_some()
                    && event.depth > 0
                {
                    // Only save the child's identity. Its local exclusion
                    // tags do not affect a directory that is not stored.
                    return Ok(xc_core::entry::WalkDecision::Include);
                }
                if !event.directory {
                    if let WalkMode::Confirm(_, Some(media)) = mode {
                        if media.is_output_path(event.disk, self.follow_symlinks) {
                            if self.warnings.enabled(Warning::IgnoreArchive) {
                                eprintln!(
                                    "xct: {}: archive cannot contain itself; not dumped",
                                    event.path.display()
                                );
                            }
                            return Ok(xc_core::entry::WalkDecision::Skip);
                        }
                    }
                }
                filter.visit(event).map_err(Into::into)
            },
            move |path, depth, metadata| {
                if (self.incremental.is_none() || depth == 0)
                    && self
                        .newer
                        .is_some_and(|threshold| !threshold.retains(metadata))
                {
                    if !quiet
                        && self.incremental.is_none()
                        && self.verbose > 0
                        && self.warnings.enabled(Warning::FileUnchanged)
                    {
                        eprintln!("xct: {}: file is unchanged; not dumped", path.display());
                    }
                    return false;
                }
                if metadata.file_type().is_socket() {
                    if !quiet && self.warnings.enabled(Warning::FileIgnored) {
                        eprintln!("xct: {}: socket ignored", path.display());
                    }
                    return false;
                }
                true
            },
            move |path, depth| {
                let WalkMode::Confirm(confirm, _) = mode else {
                    return Ok(true);
                };
                if depth == 0 {
                    confirm
                        .ask("add", without_trailing_slash(&operand.name))
                        .map_err(Into::into)
                } else if operand.name.is_absolute() {
                    confirm
                        .ask("add", &Path::new("/").join(path))
                        .map_err(Into::into)
                } else {
                    confirm.ask("add", path).map_err(Into::into)
                }
            },
        )
        .map(|source| source.map_err(xc_core::Error::into_anyhow))
    }

    fn archive_member(&self, path: &Path) -> Result<PathBuf> {
        if self.absolute_names.is_some() {
            Ok(without_trailing_slash(path).to_path_buf())
        } else {
            member_name(path).map_err(xc_core::Error::into_anyhow)
        }
    }

    fn interactive_sources<'a>(
        &'a self,
        walk: InteractiveWalk<'a>,
    ) -> impl Iterator<Item = Result<Source>> + 'a {
        walk.operands
            .iter()
            .flat_map(move |operand| {
                let begin = || -> Result<Option<_>> {
                    let member = self.archive_member(&operand.name)?;
                    let scope = self.write_scope(operand);
                    if names::excluded(
                        &self.exclude[..scope.patterns],
                        names::member_bytes(&member),
                    ) {
                        return Ok(None);
                    }
                    let disk = operand.directory.join(&operand.name);
                    if let Some(media) = walk.interactive_media {
                        if media.is_output_path(&disk, self.follow_symlinks) {
                            if self.warnings.enabled(Warning::IgnoreArchive) {
                                eprintln!(
                                    "xct: {}: archive cannot contain itself; not dumped",
                                    member.display()
                                );
                            }
                            return Ok(None);
                        }
                    }
                    if walk.mutation
                        && !walk
                            .confirm
                            .ask("add", without_trailing_slash(&operand.name))?
                    {
                        return Ok(None);
                    }
                    let depth_limit = if self.write_recursive(operand) {
                        usize::MAX
                    } else {
                        0
                    };
                    Ok(Some(self.walk_operand(
                        operand,
                        member,
                        walk.outputs,
                        walk.archive_inode,
                        depth_limit,
                        WalkMode::Confirm(walk.confirm, walk.interactive_media),
                    )))
                };
                let (err, iter) = match begin() {
                    Ok(iter) => (None, iter),
                    Err(error) => (Some(Err(error)), None),
                };
                err.into_iter()
                    .chain(iter.into_iter().flatten())
                    .inspect(move |source| {
                        if self.absolute_names.is_none()
                            && operand.name.is_absolute()
                            && source.is_ok()
                            && !walk.warned_absolute.replace(true)
                        {
                            eprintln!("xct: Removing leading `/' from member names");
                        }
                    })
            })
            .filter_map(move |source| match source {
                Ok(source) => Some(Ok(source)),
                Err(error) if error.is::<interactive::Failed>() => Some(Err(error)),
                Err(error) => {
                    source_diagnostic(&error, self);
                    walk.scan_failed.set(true);
                    None
                }
            })
    }

    fn protects_volume_input(
        &self,
        operands: &[Operand],
        streamed: &RefCell<Streamed>,
        outputs: &[&Path],
        archive_inode: Option<(u64, u64)>,
        id: (u64, u64),
    ) -> Result<bool> {
        let matches = |source: &Source| (source.metadata.dev(), source.metadata.ino()) == id;
        if streamed.borrow().sources.iter().any(matches) {
            return Ok(true);
        }
        // Only scan without confirmation when an existing output might
        // be an alias for an input that has not been offered yet.
        for operand in operands {
            let depth = if self.write_recursive(operand) {
                usize::MAX
            } else {
                0
            };
            let name = self.archive_member(&operand.name)?;
            for candidate in self.walk_operand(
                operand,
                name,
                outputs,
                archive_inode,
                depth,
                WalkMode::CheckOutput,
            ) {
                xc_core::check_interrupt()?;
                if candidate.as_ref().is_ok_and(matches) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    fn keep_interactive_source(
        &self,
        source: &Result<Source>,
        media: Option<&volumes::InteractiveMedia<'_>>,
    ) -> bool {
        if let Some((media, source)) = media.zip(source.as_ref().ok()) {
            if media.is_output(source) {
                if self.warnings.enabled(Warning::IgnoreArchive) {
                    eprintln!(
                        "xct: {}: archive cannot contain itself; not dumped",
                        source.entry.path.display()
                    );
                }
                return false;
            }
        }
        true
    }
}

#[derive(Clone, Copy)]
enum WalkMode<'a> {
    Normal,
    Confirm(&'a Confirm<'a>, Option<&'a volumes::InteractiveMedia<'a>>),
    CheckOutput,
}

#[derive(Clone, Copy)]
struct InteractiveWalk<'a> {
    operands: &'a [Operand],
    outputs: &'a [&'a Path],
    archive_inode: Option<(u64, u64)>,
    confirm: &'a Confirm<'a>,
    interactive_media: Option<&'a volumes::InteractiveMedia<'a>>,
    mutation: bool,
    scan_failed: &'a Cell<bool>,
    warned_absolute: &'a Cell<bool>,
}

struct Streamed {
    sources: Vec<Source>,
    removal: Option<removals::Plan>,
}

impl Streamed {
    fn new(remove: bool) -> Self {
        Self {
            sources: Vec::new(),
            removal: remove.then(removals::Plan::default),
        }
    }

    fn record(&mut self, source: &Source) {
        if let Some(plan) = &mut self.removal {
            plan.push(source);
        }
        self.sources.push(source.clone());
    }

    fn complete(&mut self, index: usize) {
        if let Some(plan) = &mut self.removal {
            plan.complete(index);
        }
    }
}

fn without_trailing_slash(path: &Path) -> &Path {
    let bytes = path.as_os_str().as_bytes();
    let end = bytes
        .iter()
        .rposition(|&byte| byte != b'/')
        .map_or(bytes.len().min(1), |n| n + 1);
    Path::new(OsStr::from_bytes(&bytes[..end]))
}

fn unquote(bytes: &[u8]) -> Cow<'_, [u8]> {
    if !bytes.contains(&b'\\') {
        return Cow::Borrowed(bytes);
    }
    let mut out = Vec::with_capacity(bytes.len());
    let mut rest = bytes;
    while let [byte, tail @ ..] = rest {
        rest = tail;
        if *byte != b'\\' || rest.is_empty() {
            out.push(*byte);
            continue;
        }
        let code = rest[0];
        rest = &rest[1..];
        let decoded = match code {
            b'a' => 7,
            b'b' => 8,
            b'f' => 12,
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'v' => 11,
            b'\\' => b'\\',
            b'0'..=b'7' => {
                let mut n = code - b'0';
                for _ in 0..2 {
                    let Some(&digit @ b'0'..=b'7') = rest.first() else {
                        break;
                    };
                    n = n.wrapping_mul(8).wrapping_add(digit - b'0');
                    rest = &rest[1..];
                }
                n
            }
            other => {
                out.push(b'\\');
                other
            }
        };
        out.push(decoded);
    }
    Cow::Owned(out)
}

trait SplitByte {
    fn split_once_byte(&self, needle: u8) -> (&[u8], Option<&[u8]>);
}

impl SplitByte for [u8] {
    fn split_once_byte(&self, needle: u8) -> (&[u8], Option<&[u8]>) {
        match self.iter().position(|b| *b == needle) {
            Some(i) => (&self[..i], Some(&self[i + 1..])),
            None => (self, None),
        }
    }
}

fn number(arg: Option<&OsStr>) -> Result<usize> {
    arg.and_then(OsStr::to_str)
        .context("invalid number")?
        .parse()
        .context("invalid number")
}

fn strip_count(arg: &OsStr) -> Result<usize> {
    let bytes = arg.as_bytes();
    let start = bytes
        .iter()
        .take_while(|&&byte| matches!(byte, b'\t'..=b'\r' | b' '))
        .count();
    if let Some(count) = std::str::from_utf8(&bytes[start..])
        .ok()
        .and_then(|arg| arg.parse().ok())
    {
        return Ok(count);
    }
    let mut escaped = Vec::new();
    Quoting::default().diagnostic(&mut escaped, Path::new(arg))?;
    Err(usage(
        2,
        format!(
            "{}: Invalid number of elements",
            String::from_utf8_lossy(&escaped)
        ),
    ))
}

fn process_umask() -> Option<u32> {
    fs::read_to_string("/proc/self/status")
        .ok()?
        .lines()
        .find_map(|line| u32::from_str_radix(line.strip_prefix("Umask:")?.trim(), 8).ok())
}

/// Print the engine's warnings the way GNU tar words them.
fn report_engine_warning(warning: &xc_core::diagnostics::Warning) {
    use xc_core::diagnostics::Warning as W;
    match warning {
        W::ArchiveContainsItself { path } => {
            eprintln!(
                "xct: {}: archive cannot contain itself; not dumped",
                path.display()
            );
        }
        W::OtherFilesystem { path } => {
            eprintln!(
                "xct: {}: file is on a different filesystem; not dumped",
                path.display()
            );
        }
        W::SelinuxRead { path, call, reason } => {
            eprintln!("xct: {}: Warning: Cannot {call}: {reason}", path.display());
        }
        W::SelinuxWrite { path, call, reason } => {
            eprintln!(
                "xct: {call}: Cannot set SELinux context for file '{}': {reason}",
                path.display()
            );
        }
        other => eprintln!("xct: {other:?}"),
    }
}

pub fn run(args: Vec<OsString>) -> Result<i32> {
    xc_core::diagnostics::scope(report_engine_warning, || run_with(args))
}

fn run_with(args: Vec<OsString>) -> Result<i32> {
    let defaults = std::env::var_os("TAR_OPTIONS");
    let mut options = Options::parse(args, defaults.as_deref())?;
    if let Some(show) = options.show {
        match show {
            "help" => {
                print!("{HELP}");
                if options.tape_selector.is_some() {
                    println!("  -[0-7][lmh]          Specify drive and density");
                }
            }
            "usage" => println!("Usage: xct [OPTION...] [FILE]..."),
            "version" => println!("xct {}", env!("CARGO_PKG_VERSION")),
            "defaults" => println!(
                "--format=gnu -f{} -b20 --quoting-style=escape",
                tape::DEFAULT_ARCHIVE
            ),
            "snapshot-ranges" => incremental::show_field_ranges(&mut io::stdout().lock())?,
            _ => unreachable!(),
        }
        return Ok(0);
    }
    let action = options
        .action
        .context("you must specify one of -c, -t, -x, or -d (try --help)")?;
    same_order::resolve(&mut options, action)?;
    if action == Action::TestLabel {
        if options.members.is_empty() {
            options.verbose = options.verbose.saturating_add(1);
        }
    } else if options.utc {
        options.verbose = 2;
    }
    if options.legacy_o {
        // GNU applies the historical switch after resolving the operation
        // and after all explicit format and ownership options.
        if action == Action::Create {
            options.style = Style::V7;
            options.style_explicit = true;
        } else {
            options.preserve_owner = false;
        }
    }
    if options.metadata.pax.active {
        if !options.style_explicit {
            options.style = Style::Pax;
        }
        if !matches!(action, Action::List | Action::Extract | Action::Compare)
            && options.style != Style::Pax
        {
            return Err(usage(2, "--pax-option can be used only on POSIX archives"));
        }
        if matches!(
            action,
            Action::Append | Action::Update | Action::Delete | Action::Concatenate
        ) && options.metadata.pax.global_overrides()
        {
            return Err(usage(2, "can't update global extended header record"));
        }
    }
    labels::validate(&options, action == Action::Create)?;
    if action == Action::Create {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs());
        options.label_time = now;
        options.metadata.pax.start_time = now;
    }
    if action == Action::Extract {
        options.umask = process_umask();
    }
    if let (Some(incremental::Mode::Listed(_)), Some(newer)) = (&options.incremental, options.newer)
    {
        if options.listed_incremental_in_env == newer.in_env {
            return Err(usage(
                2,
                "'--listed-incremental' cannot be used with '--newer'",
            ));
        }
        if !options.listed_incremental_in_env {
            options.incremental = Some(incremental::Mode::Standalone);
        }
        if action == Action::Create {
            // Snapshot setup replaces the explicit cutoff in this mixed
            // TAR_OPTIONS case. The parsed date can still be reported.
            options.newer = None;
        } else if options.listed_incremental_in_env {
            options.newer = Some(dates::Threshold {
                time: FileTime::zero(),
                ..newer
            });
        }
    }
    if options.incremental.is_some() {
        ensure!(
            matches!(
                action,
                Action::Create | Action::List | Action::Extract | Action::Compare
            ),
            "incremental mode requires create, list, extract, or compare"
        );
    }
    if options.level.is_some() && !matches!(options.incremental, Some(incremental::Mode::Listed(_)))
    {
        eprintln!("xct: --level is meaningless without --listed-incremental");
    }
    if options.occurrence != 0 {
        if action == Action::TestLabel && !options.members.is_empty() {
            return Err(usage(
                2,
                "'--occurrence' cannot be used with '--test-label'",
            ));
        }
        if !matches!(
            action,
            Action::Compare | Action::Delete | Action::Extract | Action::List
        ) {
            return Err(usage(
                2,
                "--occurrence requires compare, delete, extract, or list",
            ));
        }
        if options.members.is_empty()
            && !(options.ordered_names.is_some() && options.used_file_list)
            && !options.ordered_names.as_ref().is_some_and(|steps| {
                steps
                    .iter()
                    .any(|step| matches!(step, same_order::Step::Name(_)))
            })
        {
            return Err(usage(2, "--occurrence is meaningless without a file list"));
        }
    }
    if let Some(name) = options.starting.clone() {
        if action == Action::TestLabel {
            return Err(usage(
                2,
                "'--starting-file' cannot be used with '--test-label'",
            ));
        }
        if !matches!(action, Action::Compare | Action::Extract | Action::List) {
            return Err(usage(
                2,
                "--starting-file requires compare, extract, or list",
            ));
        }
        if options.same_order_in_env.is_none() {
            options.members.insert(
                0,
                Operand {
                    name,
                    directory: PathBuf::from("."),
                    recursive: options.recursive,
                    matching: options.matching,
                    exclusions: options.exclusion_scope(),
                },
            );
        }
    }
    if !matches!(action, Action::List | Action::Extract | Action::Compare)
        && !options.style.has_pax_attributes()
    {
        let attributes = &options.metadata.attributes;
        if let Some(option) = [
            (attributes.acls, "--acls"),
            (attributes.selinux, "--selinux"),
            (attributes.xattrs, "--xattrs"),
        ]
        .into_iter()
        .find_map(|(enabled, option)| enabled.then_some(option))
        {
            return Err(usage(
                2,
                format!("{option} can be used only on POSIX archives"),
            ));
        }
    }
    if matches!(action, Action::Create | Action::Append | Action::Update) {
        if let Some(mode) = options
            .metadata
            .mode
            .as_mut()
            .filter(|mode| mode.needs_umask())
        {
            mode.set_umask(process_umask().context("reading process umask for --mode")?);
        }
        if (options.metadata.sparse.enabled || options.incremental.is_some())
            && !options.style.has_gnu_extensions()
        {
            return Err(usage(
                2,
                "GNU features wanted on incompatible archive format",
            ));
        }
        if options.style == Style::Pax {
            if let Some((major, minor)) = options.metadata.sparse.version {
                ensure!(
                    matches!((major, minor), (0, 0) | (0, 1) | (1, 0)),
                    "unsupported PAX sparse version {major}.{minor}"
                );
            }
        }
        if options.metadata.clamp && options.metadata.time.is_none() {
            return Err(usage(
                2,
                "--clamp-mtime needs a date specified using --mtime",
            ));
        }
    }
    let archive = options
        .archive
        .clone()
        .or_else(|| std::env::var_os("TAPE").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from(tape::DEFAULT_ARCHIVE));
    if let (Some(from_env), Some((_, top_from_env))) =
        (options.absolute_names, &options.top_level_option)
    {
        if from_env == *top_from_env {
            return Err(usage(
                2,
                "'--one-top-level' cannot be used with '--absolute-names'",
            ));
        }
        if from_env {
            options.absolute_names = None;
        } else {
            options.top_level_option = None;
        }
    }
    if let Some((option, _)) = &options.top_level_option {
        let top = option.as_ref().map(PathBuf::from).or_else(|| derive_top_level(&archive))
            .ok_or_else(|| usage(2, "Cannot deduce top-level directory name; please set it explicitly with --one-top-level=DIR"))?;
        if matches!(action, Action::List | Action::Compare | Action::Extract) {
            let top = if option.is_none() {
                stripped(&top, 0)?.context("invalid top-level directory")?
            } else {
                top
            };
            ensure!(
                !top.as_os_str().is_empty(),
                "--one-top-level requires a nonempty relative directory"
            );
            ensure!(
                action != Action::Extract || options.incremental.is_none(),
                "--one-top-level with incremental extraction is not implemented"
            );
            options.top_level = Some(top);
        }
    }
    ensure!(
        !options.transforms.active() || options.incremental.is_none(),
        "name transformations with incremental archives are not implemented"
    );
    if let Some(method) = &options.backup_option {
        let policy = backup::Policy::parse(method.as_deref(), options.backup_suffix.take())?;
        if !(action == Action::Extract && (options.to_stdout || options.to_command.is_some())) {
            options.backup = policy;
        }
    }
    if !options.volumes.active && !options.archive_tail.is_empty() {
        return Err(usage(2, "Multiple archive files require '-M' option"));
    }
    if options.volumes.active {
        if options.verify {
            return Err(usage(2, "Cannot verify multi-volume archives"));
        }
        if options
            .volumes
            .length
            .is_some_and(|length| length < options.record_size as u64)
        {
            return Err(usage(2, "Volume length cannot be less than record size"));
        }
        ensure!(
            matches!(
                action,
                Action::Create
                    | Action::List
                    | Action::Extract
                    | Action::Compare
                    | Action::TestLabel
                    | Action::Append
                    | Action::Update
                    | Action::Concatenate
            ),
            "multi-volume deletion is not supported"
        );
        if options.filter.is_some() {
            return Err(usage(2, "Cannot use multi-volume compressed archives"));
        }
        if matches!(
            action,
            Action::Create | Action::Append | Action::Update | Action::Concatenate
        ) && !options.style.has_gnu_extensions()
        {
            return Err(usage(
                2,
                "GNU features wanted on incompatible archive format",
            ));
        }
        ensure!(
            std::iter::once(&archive)
                .chain(&options.archive_tail)
                .all(|path| path != Path::new("-")),
            "multi-volume archives require named local or remote media"
        );
    }
    if options.volumes.active || options.volumes.number_file.is_some() {
        volumes::validate_state_files(&options, action, &archive)?;
    }
    if options.verify {
        if options.filter.is_some() {
            return Err(usage(2, "Cannot verify compressed archives"));
        }
        ensure!(
            matches!(
                action,
                Action::Create
                    | Action::Append
                    | Action::Update
                    | Action::Concatenate
                    | Action::Delete
            ),
            "--verify requires an archive-writing operation"
        );
        ensure!(
            archive != Path::new("-"),
            "Cannot verify stdin/stdout archive"
        );
    }
    if options.filter.is_some() {
        match action {
            Action::Append | Action::Update | Action::Delete => {
                return Err(usage(2, "Cannot update compressed archives"));
            }
            Action::Concatenate => {
                return Err(usage(2, "Cannot concatenate compressed archives"));
            }
            _ => {}
        }
    }
    if options.record_size == 0 {
        if action == Action::Create && options.members.is_empty() && !options.used_file_list {
            return Err(usage(2, "Cowardly refusing to create an empty archive"));
        }
        return Err(fatal("Invalid value for record_size"));
    }
    // GNU's record count is a signed int. Don't let a byte count accepted
    // by the parser wrap that count, or exceed Rust's allocation range.
    if options.record_size / 512 > i32::MAX as usize || options.record_size > isize::MAX as usize {
        return Err(fatal("memory exhausted"));
    }
    let volume_number = (!options.volumes.active || action == Action::TestLabel)
        .then(|| volumes::read_number(&options.volumes))
        .transpose()?;
    let mut listing = &Listing::open(&options, action, &archive)?;
    if options.verbose > 0 || action == Action::List {
        options.dates.print(options.utc);
    }
    for notice in &options.file_list_notices {
        notice.print(options.warnings.enabled(Warning::FilenameWithNuls));
    }
    let result = match action {
        Action::Create => create(&options, &archive, listing),
        Action::List | Action::Extract | Action::Compare => {
            read_archive(&options, action, &archive, listing)
        }
        Action::TestLabel => labels::test_archive(&options, &archive, listing),
        _ => mutate(&options, action, &archive, listing),
    }
    .map_err(volumes::prompt_error)
    .map_err(record::read_error)?;
    listing.flush()?;
    if let Some(number) = volume_number {
        volumes::write_number(&options.volumes, number)?;
    }
    if (options.file_list_errors || options.pax_errors) && result != 2 {
        eprintln!("xct: Exiting with failure status due to previous errors");
        return Ok(2);
    }
    Ok(result)
}

fn derive_top_level(archive: &Path) -> Option<PathBuf> {
    let basename = archive.file_name()?.as_bytes();
    let dot = basename.iter().rposition(|&b| b == b'.')?;
    let suffix = &basename[dot + 1..];
    Compression::by_suffix(suffix)?;
    let name = &basename[..dot];
    let name = if suffix.starts_with(b"t") || name.len() <= 4 {
        name
    } else {
        name.strip_suffix(b".tar").unwrap_or(name)
    };
    (!name.is_empty()).then(|| PathBuf::from(OsStr::from_bytes(name)))
}

fn write_name(options: &Options, path: &Path, kind: ArchiveName) -> Result<PathBuf> {
    options.transforms.path(
        path,
        match kind {
            ArchiveName::Member => transform::MEMBER,
            ArchiveName::Hardlink => transform::HARDLINK,
            ArchiveName::Symlink => transform::SYMLINK,
        },
    )
}

fn create(options: &Options, archive: &Path, listing: &Listing) -> Result<i32> {
    if options.members.is_empty() && !options.used_file_list {
        return Err(usage(2, "Cowardly refusing to create an empty archive"));
    }
    let confirm = Confirm::new(options, archive, Action::Create, listing);
    let interactive_walk = confirm.enabled() && options.incremental.is_none();
    if matches!(options.incremental, Some(incremental::Mode::Listed(_))) {
        if let Some(first) = options.members.first() {
            let cwd = fs::canonicalize(&first.directory).ok();
            if options.members.iter().any(|operand| {
                operand.directory != first.directory
                    && (cwd.is_none() || fs::canonicalize(&operand.directory).ok() != cwd)
            }) {
                return Err(usage(
                    2,
                    "Using -C option inside file list is not allowed with --listed-incremental",
                ));
            }
        }
    }
    let filter = options.create_filter(archive);
    let checkpoint = options
        .checkpoint
        .active()
        .then(|| checkpoint::Run::new(options, archive, Action::Create, listing))
        .transpose()?;
    let remote = remote::target(options, archive).is_some();
    let canonical = if remote {
        None
    } else {
        xc_core::canonical_output(archive)?
    };
    let archive_inode = if remote {
        None
    } else if archive == Path::new("-") {
        xc_core::file_identity(io::stdout().as_fd())
    } else if options.remove_files || confirm.enabled() {
        // A regular archive reached through a symlink must never be
        // selected for source removal or an interactive write.
        fs::metadata(archive)
            .ok()
            .filter(|m| m.is_file())
            .map(|m| (m.dev(), m.ino()))
    } else {
        None
    };
    let other_outputs = options
        .archive_tail
        .iter()
        .filter(|path| remote::target(options, path).is_none())
        .filter_map(|path| {
            xc_core::canonical_output(path)
                .map_err(xc_core::Error::into_anyhow)
                .transpose()
        })
        .collect::<Result<Vec<_>>>()?;
    let volume_number_path = volumes::number_file_destination(&options.volumes);
    let outputs = canonical
        .iter()
        .chain(&other_outputs)
        .chain(&volume_number_path)
        .chain(listing.paths())
        .map(PathBuf::as_path)
        .collect::<Vec<_>>();
    let backup = options
        .incremental
        .as_ref()
        .map(|mode| incremental::Run::start(mode, options, canonical.as_deref()))
        .transpose()?;
    let mut sources = Vec::new();
    let mut candidates = Vec::new();
    let mut errors = backup.is_some() && options.report_unused_options()?;
    let mut scan_failed = false;
    let mut warned_absolute = false;
    for operand in options.members.iter().filter(|_| !interactive_walk) {
        if options.absolute_names.is_none() && operand.name.is_absolute() && !warned_absolute {
            warned_absolute = true;
            eprintln!("xct: Removing leading `/' from member names");
        }
        let member = options.archive_member(&operand.name)?;
        let recursive = options.write_recursive(operand);
        let depth = if recursive {
            usize::MAX
        } else {
            usize::from(backup.is_some())
        };
        for source in options.walk_operand(
            operand,
            member.clone(),
            &outputs,
            archive_inode,
            depth,
            WalkMode::Normal,
        ) {
            match source {
                Ok(source) if backup.is_some() => {
                    let explicit = source.entry.path == member;
                    let snapshot_only =
                        !explicit && !recursive && matches!(source.entry.kind, Kind::Directory);
                    candidates.push(incremental::Candidate {
                        source,
                        absolute: operand.name.is_absolute(),
                        explicit,
                        snapshot_only,
                    });
                }
                Ok(source) => sources.push(source),
                Err(error) => {
                    source_diagnostic(&error, options);
                    errors |= !options.ignore_failed_read;
                    scan_failed = true;
                }
            }
        }
    }
    let absolute = if confirm.enabled() {
        candidates
            .iter()
            .filter(|candidate| candidate.absolute && !candidate.snapshot_only)
            .map(|candidate| candidate.source.entry.path.clone())
            .collect::<std::collections::HashSet<_>>()
    } else {
        std::collections::HashSet::new()
    };
    let plan = backup
        .as_ref()
        .map(|run| run.plan(candidates))
        .transpose()?;
    let sources = plan
        .as_ref()
        .map_or(sources.as_slice(), |plan| plan.sources.as_slice());
    let mut removal =
        (options.remove_files && !confirm.enabled()).then(|| removals::Plan::new(sources));
    let streamed = RefCell::new(Streamed::new(options.remove_files && confirm.enabled()));
    let protects_input = |id| {
        options.protects_volume_input(&options.members, &streamed, &outputs, archive_inode, id)
    };
    let interactive_media = (interactive_walk && options.volumes.active)
        .then(|| volumes::InteractiveMedia::new(&protects_input));
    let stream_failed = Cell::new(false);
    let stream_warned = Cell::new(false);
    let mut complete = |index| {
        if let Some(removal) = &mut removal {
            removal.complete(index);
        }
        if confirm.enabled() {
            streamed.borrow_mut().complete(index);
        }
    };
    let mut verbose = listing;
    let label = labels::for_volume(options, 1);
    let show_initial_label = || -> Result<()> {
        if options.style == Style::Gnu && options.verbose > 0 {
            if let Some(label) = &label {
                labels::print(listing, label, options, 0, &Pax::default(), 0)?;
            }
        }
        Ok(())
    };
    if !options.volumes.active {
        show_initial_label()?;
    }
    let mut announce = |entry: &Entry, header: &Header, pax: &Pax, block| {
        display(listing, entry, header, pax, options, block).map_err(Into::into)
    };
    let map = |path: &Path, kind| write_name(options, path, kind).map_err(Into::into);
    let mut metadata_error = |error: &AccountRange| {
        eprintln!("xct: {error}");
        errors = true;
        scan_failed = true;
    };
    let mut read_issues = WriteReadIssues::default();
    let mut read_failure = |source: &Source, error| {
        read_issues
            .report(options, source, error)
            .map_err(Into::into)
    };
    let mut write_archive = |out: &mut dyn Write, tracking: Option<&tarball::volume::Tracking>| {
        if backup.is_some() {
            options.check_unused_directories()?;
        }
        let verbose =
            (options.verbose > 0).then_some(&mut announce as &mut tarball::HeaderVisitor<'_>);
        let settings = CreateSettings {
            style: options.style,
            record_size: tracking.is_none().then_some(options.record_size),
            metadata: &options.metadata,
            dumpdirs: plan.as_ref().map(|plan| &plan.dumpdirs),
            names: NameWriting {
                map: options.transforms.active().then_some(&map),
                show_stored: options.show_transformed,
            },
            metadata_error: Some(&mut metadata_error),
            read_failure: Some(&mut read_failure),
            completed_source: options
                .remove_files
                .then_some(&mut complete as &mut dyn FnMut(usize)),
            label: label.as_ref(),
        };
        if interactive_walk {
            let sources = options
                .interactive_sources(InteractiveWalk {
                    operands: &options.members,
                    confirm: &confirm,
                    interactive_media: interactive_media.as_ref(),
                    outputs: &outputs,
                    archive_inode,
                    mutation: false,
                    scan_failed: &stream_failed,
                    warned_absolute: &stream_warned,
                })
                .filter(|source| {
                    options.keep_interactive_source(source, interactive_media.as_ref())
                })
                .inspect(|source| {
                    if let Ok(source) = source {
                        streamed.borrow_mut().record(source);
                    }
                })
                .map(|source| source.map_err(xc_core::Error::from));
            tarball::create_streaming(
                out,
                sources,
                &Progress::default(),
                verbose,
                settings,
                tracking,
            )
        } else if confirm.enabled() {
            // GNU incremental backups build the dump listing first and
            // approve each planned entry independently.
            let inputs = sources.iter().filter_map(|source| {
                let name = &source.entry.path;
                let decision = if absolute.contains(name) {
                    confirm.ask("add", &Path::new("/").join(name))
                } else {
                    confirm.ask("add", without_trailing_slash(name))
                };
                match decision {
                    Ok(false) => None,
                    Ok(true) => {
                        streamed.borrow_mut().record(source);
                        Some(Ok(source))
                    }
                    Err(error) => Some(Err(error.into())),
                }
            });
            tarball::create_streaming(
                out,
                inputs,
                &Progress::default(),
                verbose,
                settings,
                tracking,
            )
        } else {
            tarball::create_tracked(
                out,
                sources,
                &Progress::default(),
                verbose,
                settings,
                tracking,
            )
        }
    };
    let mut remote_verify = None;
    let mut local_verify = filters::Written::Closed;
    if options.volumes.active {
        let tracking = tarball::volume::Tracking::default();
        let mut writer = volumes::Writer::open(
            options,
            archive,
            sources,
            &tracking,
            listing,
            checkpoint.as_ref(),
            interactive_media.as_ref(),
        )?;
        show_initial_label()?;
        write_archive(&mut writer, Some(&tracking))?;
        writer.finish()?;
    } else {
        let encode = |out: &mut dyn Write| {
            if let Some(run) = &checkpoint {
                let mut records = run.writer(out);
                write_archive(&mut records, None)?;
                records.flush()?;
                Ok(())
            } else {
                write_archive(out, None).map_err(xc_core::Error::into_anyhow)
            }
        };
        if remote {
            let connection = filter.encode_remote(options, archive, encode)?;
            if options.verify && filter.is_none() {
                remote_verify = Some(connection);
            } else {
                connection.finish()?;
            }
        } else if let Some(backup) = options.backup.as_ref().filter(|_| {
            archive != Path::new("-")
                && !fs::metadata(archive).is_ok_and(|meta| {
                    meta.file_type().is_char_device() || !filter.is_none() && !meta.is_file()
                })
                && !fs::symlink_metadata(archive)
                    .is_ok_and(|meta| !meta.is_file() && !meta.is_symlink())
        }) {
            if let Some(rename) = encode_with_backup(options, &filter, archive, backup, encode)? {
                if options.verbose > 0 {
                    writeln!(
                        verbose,
                        "Renaming '{}' to '{}'",
                        rename.0.display(),
                        rename.1.display()
                    )?;
                }
            }
        } else {
            local_verify = filter.encode(options, archive, encode)?;
        }
    }
    let streamed = streamed.into_inner();
    let sources = if confirm.enabled() {
        &streamed.sources
    } else {
        sources
    };
    let removal = streamed.removal.or(removal);
    if backup.is_none() {
        options.check_unused_directories()?;
        errors |= options.report_unused_options()?;
    }
    scan_failed |= stream_failed.get();
    errors |= stream_failed.get() && !options.ignore_failed_read;
    scan_failed |= read_issues.seen;
    errors |= read_issues.failed;
    let verification = if options.verify
        && (!filter.is_none() || matches!(local_verify, filters::Written::Fifo))
    {
        // A suffix-selected encoder and a named pipe aren't seekable. Do
        // not reopen the FIFO and wait indefinitely for another producer.
        report_verify_position_failure(
            options,
            archive,
            &io::Error::from_raw_os_error(libc::ESPIPE),
        )?;
        Verification::Unavailable
    } else if let Some(connection) = remote_verify {
        verify_remote(
            options,
            archive,
            sources,
            listing,
            connection,
            checkpoint.as_ref(),
        )?
    } else if let filters::Written::Tape(written) = local_verify {
        verify_tape(
            options,
            archive,
            sources,
            listing,
            written,
            checkpoint.as_ref(),
        )?
    } else if options.verify {
        Verification::compared(verify(
            options,
            archive,
            sources,
            listing,
            checkpoint.as_ref(),
        )?)
    } else {
        Verification::NotRequested
    };
    if let Some(run) = &checkpoint {
        run.finish()?;
    }
    let different = read_issues.changed || verification == Verification::Different;
    check_source_links(options, sources);
    if !scan_failed
        && !different
        && !options.file_list_errors
        && !options.pax_errors
        && verification.allows_commit()
    {
        if let Some((backup, plan)) = backup.as_ref().zip(plan.as_ref()) {
            let mut output = listing;
            output.flush()?;
            backup.save(plan)?;
        }
    }
    if verification.allows_commit() {
        if let Some(removal) = removal {
            errors |= removal.remove(&options.metadata.atime)?;
        }
    }
    if errors {
        eprintln!("xct: Exiting with failure status due to previous errors");
        Ok(2)
    } else {
        Ok(i32::from(different))
    }
}

fn encode_with_backup(
    options: &Options,
    filter: &Compression,
    archive: &Path,
    backup: &backup::Policy,
    encode: impl FnOnce(&mut dyn Write) -> Result<()>,
) -> Result<Option<(PathBuf, PathBuf)>> {
    use cap_std::{ambient_authority, fs::Dir};
    use std::os::unix::fs::PermissionsExt;
    let parent = xc_core::parent_of(archive);
    let pending = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o666))
        .tempfile_in(parent)?;
    filter.encode(options, pending.path(), encode)?;
    xc_core::check_interrupt()?;
    let directory = Dir::open_ambient_dir(parent, ambient_authority())?;
    let leaf = Path::new(archive.file_name().context("archive must be a file")?);
    let saved = backup.make(&directory, leaf, true)?;
    match pending.persist(archive) {
        Ok(_) => Ok(saved.map(|backup| (archive.to_owned(), parent.join(backup.backup_path)))),
        Err(error) => {
            if let Some(saved) = saved {
                saved.restore().context(error.to_string())?;
            }
            Err(error.into())
        }
    }
}

fn mutation_index<R: Read + Seek + tarball::input::MediaLength>(
    file: &mut BufReader<R>,
    length: u64,
    tail: mutation::Tail,
    options: &Options,
    checkpoint: Option<&checkpoint::Run<'_>>,
) -> Result<Vec<tarball::IndexedMember>> {
    let pax = &options.metadata.pax;
    let guard = options.label.is_some();
    mutation::scan(file, length, tail, |file| {
        if checkpoint.is_none() && options.seek {
            return tarball::index_file(file, length, pax, guard, false);
        }
        let index = |input: &mut dyn tarball::input::Input| {
            if let Some(run) = checkpoint {
                tarball::index_records(run.reader(input), pax, guard, |member| {
                    if !member.global {
                        run.set_format(hooks::format(member.style));
                    }
                })
            } else {
                tarball::index_records(input, pax, guard, |_| {})
            }
        };
        if options.seek {
            index(&mut tarball::input::Seekable::new(
                file,
                options.record_size as u64,
            )?)
        } else {
            index(&mut tarball::input::Stream(file))
        }
    })
    .map_err(xc_core::Error::into_anyhow)
}

fn mutate(options: &Options, action: Action, archive: &Path, listing: &Listing) -> Result<i32> {
    if action == Action::Delete && archive == Path::new("-") {
        return delete::stream(options, archive, listing);
    }
    ensure!(
        archive != Path::new("-"),
        "this operation requires a named archive file"
    );
    if action == Action::Delete {
        if remote::target(options, archive).is_some() {
            return delete::remote(options, archive, listing);
        }
        match fs::symlink_metadata(archive) {
            Ok(meta) if meta.is_file() => return delete::regular(options, archive, listing),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return delete::regular(options, archive, listing);
            }
            Err(err) => return Err(listing::open_error(archive, err)),
            _ => {}
        }
    }
    let mut errors = action == Action::Update && options.report_unused_options()?;
    let checkpoint = options
        .checkpoint
        .active()
        .then(|| checkpoint::Run::new(options, archive, action, listing))
        .transpose()?;
    if options.members.is_empty() && options.label.is_none() && checkpoint.is_none() {
        return Ok(finish_edit_status(errors, false));
    }
    let volume_tracking = options
        .volumes
        .active
        .then(tarball::volume::Tracking::default);
    let mut volume_reader = volume_tracking
        .as_ref()
        .map(|tracking| {
            volumes::Reader::open(options, archive, action, tracking, checkpoint.as_ref())
        })
        .transpose()?;
    let volume_index = volume_reader
        .as_mut()
        .map(volumes::Reader::scan_edit)
        .transpose()?;
    let mut remote = if volume_reader.is_none() && remote::target(options, archive).is_some() {
        Some(remote::Remote::open(
            options,
            archive,
            remote::Access::ReadWrite,
        )?)
    } else {
        None
    };
    let mut tape_snapshot = None;
    let (tape_edit, mut tape_index) = if remote.is_none()
        && volume_reader.is_none()
        && fs::metadata(archive).is_ok_and(|meta| meta.file_type().is_char_device())
    {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(archive)
            .with_context(|| format!("opening {}", archive.display()))?;
        ensure!(
            tape::is_device(&file),
            "archive modification needs a regular file or tape"
        );
        if action == Action::Delete {
            tape_snapshot = Some(tempfile::tempfile().context("creating a tape archive snapshot")?);
        }
        let (edit, index) = tape::EditPoint::scan(
            file,
            options.record_size,
            &options.metadata.pax,
            options.label.is_some(),
            tape_snapshot.as_mut(),
            options.verify,
            checkpoint.as_ref(),
        )?;
        (Some(edit), index)
    } else {
        (None, Vec::new())
    };
    let tape_backed = tape_edit.is_some();
    let existing = if remote.is_some() || tape_backed || volume_reader.is_some() {
        None
    } else {
        match fs::symlink_metadata(archive) {
            Ok(meta) => {
                ensure!(meta.is_file(), "archive modification needs a regular file");
                Some(meta)
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound && action != Action::Delete => {
                None
            }
            Err(error) => {
                return Err(error).with_context(|| format!("opening {}", archive.display()));
            }
        }
    };
    let mut remote_length = 0;
    let remote_index = if let Some(conn) = &mut remote {
        remote_length = conn
            .seek(SeekFrom::End(0))
            .context("seeking to the end of the remote archive")?;
        Some(mutation_index(
            &mut BufReader::with_capacity(options.record_size, conn),
            remote_length,
            mutation::Tail::Remote,
            options,
            checkpoint.as_ref(),
        )?)
    } else {
        None
    };
    let mut index = if let Some(snapshot) = tape_snapshot {
        Some(mutation::Indexed::captured(
            snapshot,
            std::mem::take(&mut tape_index),
        ))
    } else {
        existing
            .as_ref()
            .map(|_| {
                mutation::Indexed::read(archive, |file, length| {
                    mutation_index(
                        file,
                        length,
                        mutation::Tail::Local,
                        options,
                        checkpoint.as_ref(),
                    )
                    .map_err(Into::into)
                })
            })
            .transpose()?
    };
    let members = index
        .as_ref()
        .map(|index| index.members.as_slice())
        .or(remote_index.as_deref())
        .or_else(|| volume_index.as_ref().map(|(members, _)| members.as_slice()))
        .unwrap_or(&tape_index);
    let append_style = members
        .iter()
        .rev()
        .find(|record| !record.global)
        .map(|record| record.style)
        .or_else(|| {
            volume_reader
                .as_ref()
                .and_then(volumes::Reader::detached_style)
        })
        .unwrap_or(options.style);
    let last_long_fields = members.last().map_or(0, |record| record.legacy_blocks);
    let initial_label = members.first().and_then(|member| member.label.as_ref());
    let pax_label = members
        .first()
        .filter(|member| member.global)
        .and_then(|member| member.label.clone())
        .or_else(|| {
            volume_reader
                .as_ref()
                .and_then(volumes::Reader::detached_pax_label)
        });
    // The volume transport validates its physical labels before indexing.
    if volume_reader.is_none() {
        labels::check(options, initial_label)?;
    }
    if options.members.is_empty()
        && (checkpoint.is_none() || tape_backed)
        && !(tape_backed && action == Action::Delete)
    {
        if let Some(reader) = volume_reader {
            reader.finish()?;
        }
        if let Some(connection) = remote {
            connection.finish()?;
        }
        if let Some(edit) = tape_edit {
            edit.close().context("closing tape archive")?;
        }
        if let Some(run) = &checkpoint {
            run.finish()?;
        }
        return Ok(finish_edit_status(errors, false));
    }
    if let Some(run) = &checkpoint {
        if existing.is_none() && !tape_backed && remote.is_none() && volume_reader.is_none() {
            run.before_record(false)?;
        }
    }
    let confirm = Confirm::new(options, archive, action, listing);
    let interactive_append = confirm.enabled() && matches!(action, Action::Append | Action::Update);
    let interactive_stream = interactive_append && !tape_backed;
    let output = if remote::target(options, archive).is_none()
        && matches!(action, Action::Append | Action::Update)
    {
        xc_core::canonical_output(archive)?
    } else {
        None
    };
    let volume_number_path = volumes::number_file_destination(&options.volumes);
    let outputs = output
        .iter()
        .chain(&volume_number_path)
        .chain(listing.paths())
        .map(PathBuf::as_path)
        .collect::<Vec<_>>();
    let plan = edit_names::plan(options, action, members)?;
    let operands = plan.operands.as_ref();
    errors |= plan.read_failed && !options.ignore_failed_read;
    let finish_status = |errors, different| {
        Ok(finish_edit_status(
            errors | plan.report_missing(options)?,
            different,
        ))
    };
    let mut removed = Vec::new();
    let mut delete_selection = None;
    let mut sources = Vec::new();
    let mut appendices = Vec::new();
    match action {
        Action::Append | Action::Update => {
            if tape_backed && interactive_append {
                // Confirm before positioning an in-place edit.
                let scan_failed = Cell::new(false);
                let warned_absolute = Cell::new(false);
                sources = options
                    .interactive_sources(InteractiveWalk {
                        operands,
                        confirm: &confirm,
                        interactive_media: None,
                        outputs: &outputs,
                        archive_inode: None,
                        mutation: true,
                        scan_failed: &scan_failed,
                        warned_absolute: &warned_absolute,
                    })
                    .collect::<Result<_>>()?;
                errors |= scan_failed.get() && !options.ignore_failed_read;
            } else {
                for operand in operands.iter().filter(|_| !interactive_stream) {
                    let name = options.archive_member(&operand.name)?;
                    let depth = if options.write_recursive(operand) {
                        usize::MAX
                    } else {
                        0
                    };
                    for source in
                        options.walk_operand(operand, name, &outputs, None, depth, WalkMode::Normal)
                    {
                        match source {
                            Ok(source) => sources.push(source),
                            Err(error) => {
                                errors |= !options.ignore_failed_read;
                                source_diagnostic(&error, options);
                            }
                        }
                    }
                }
            }
            if let Some(reader) = &volume_reader {
                sources.retain(|source| {
                    let id = (source.metadata.dev(), source.metadata.ino());
                    if reader.local_ids().contains(&id) {
                        if options.warnings.enabled(Warning::IgnoreArchive) {
                            eprintln!(
                                "xct: {}: file is the archive; not dumped",
                                source.entry.path.display()
                            );
                        }
                        false
                    } else {
                        true
                    }
                });
            }
        }
        Action::Delete => {
            let mut selector = Selection::new(options, false)?;
            for member in members {
                removed.push(if options.members.is_empty() {
                    false
                } else if member.global {
                    // GNU keeps the first global record only when already
                    // consumed as part of a successful volume-label guard.
                    options.label.is_none() || member.start != 0
                } else {
                    selector.select(&member.name, true)?.is_some()
                });
            }
            delete_selection = Some(selector);
        }
        Action::Concatenate => {
            for operand in operands.iter() {
                let path = operand.directory.join(&operand.name);
                if options.excluded(&operand.name) {
                    continue;
                }
                if !confirm.ask("add", without_trailing_slash(&operand.name))? {
                    continue;
                }
                let file = OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NONBLOCK)
                    .open(&path)
                    .with_context(|| format!("opening {}", path.display()))?;
                let meta = file.metadata()?;
                ensure!(
                    existing
                        .as_ref()
                        .is_none_or(|m| meta.dev() != m.dev() || meta.ino() != m.ino())
                        && volume_reader.as_ref().is_none_or(|reader| {
                            !reader.local_ids().contains(&(meta.dev(), meta.ino()))
                        }),
                    "cannot concatenate an archive to itself"
                );
                // GNU copies each full source file, including end markers.
                ensure!(
                    meta.is_file(),
                    "archive concatenation needs a regular source file"
                );
                appendices.push(Appendix::open(file, meta.len(), volume_reader.is_some())?);
            }
        }
        _ => unreachable!(),
    }
    let existing_archive = tape_backed
        || existing.is_some()
        || remote_length != 0
        || volume_index
            .as_ref()
            .is_some_and(|(_, marker)| *marker != 0);
    let no_deletion = (existing_archive || remote.is_some())
        && action == Action::Delete
        && !removed.iter().any(|&b| b);
    let no_update = existing_archive
        && action == Action::Update
        && sources.is_empty()
        && !interactive_stream
        && (checkpoint.is_none() || tape_backed)
        && !(remote.is_some() && options.verify);
    if no_deletion
        || no_update
        || tape_backed && action != Action::Delete && sources.is_empty() && appendices.is_empty()
    {
        let mut different = false;
        if let Some(reader) = volume_reader {
            reader.finish()?;
        }
        if no_deletion {
            if let Some(run) = &checkpoint {
                run.mark_unchanged_tape();
            }
        }
        if let Some(connection) = remote {
            connection.finish()?;
        }
        if let Some(edit) = tape_edit {
            if no_deletion && options.verify {
                different = verify_tape(
                    options,
                    archive,
                    &[],
                    listing,
                    edit.unchanged()?,
                    checkpoint.as_ref(),
                )? == Verification::Different;
            } else {
                edit.close().context("closing tape archive")?;
            }
        }
        if let Some(selector) = &mut delete_selection {
            errors |= selector.report_missing(&mut io::stderr().lock())?;
        }
        if let Some(run) = &checkpoint {
            run.finish()?;
        }
        return finish_status(errors, different);
    }
    let mut removal =
        (options.remove_files && !interactive_stream).then(|| removals::Plan::new(&sources));
    let streamed = RefCell::new(Streamed::new(options.remove_files && interactive_stream));
    let stream_failed = Cell::new(false);
    let stream_warned = Cell::new(false);
    let protects_input =
        |id| options.protects_volume_input(operands, &streamed, &outputs, None, id);
    let interactive_media = (interactive_stream && volume_reader.is_some())
        .then(|| volumes::InteractiveMedia::new(&protects_input));
    if let Some((reader, media)) = volume_reader.as_ref().zip(interactive_media.as_ref()) {
        reader.register_scanned_media(media);
    }
    let mut interactive_inputs = interactive_stream.then(|| {
        options
            .interactive_sources(InteractiveWalk {
                operands,
                confirm: &confirm,
                interactive_media: interactive_media.as_ref(),
                outputs: &outputs,
                archive_inode: None,
                mutation: true,
                scan_failed: &stream_failed,
                warned_absolute: &stream_warned,
            })
            .filter(|source| options.keep_interactive_source(source, interactive_media.as_ref()))
            .inspect(|source| {
                if let Ok(source) = source {
                    streamed.borrow_mut().record(source);
                }
            })
            .peekable()
    });
    if volume_reader.is_some() {
        if let Some(inputs) = &mut interactive_inputs {
            // Delay positioning the last volume until the first approved
            // source. Declining everything requires no record rewrite.
            if inputs.peek().is_some_and(Result::is_err) {
                inputs.next().transpose()?;
            }
            if inputs.peek().is_none() {
                if let Some(reader) = volume_reader.take_if(|reader| !reader.is_empty()) {
                    reader.finish()?;
                    if let Some(run) = &checkpoint {
                        run.finish()?;
                    }
                    errors |= stream_failed.get() && !options.ignore_failed_read;
                    return finish_status(errors, false);
                }
            }
        }
    }
    let mut complete = |index| {
        if let Some(removal) = &mut removal {
            removal.complete(index);
        }
        if interactive_stream {
            streamed.borrow_mut().complete(index);
        }
    };
    let mut read_issues = WriteReadIssues::default();
    let volume_protected = if volume_reader.is_some() {
        let mut ids = sources
            .iter()
            .map(|src| (src.metadata.dev(), src.metadata.ino()))
            .chain(listing.identity())
            .collect::<std::collections::HashSet<_>>();
        for appendix in &appendices {
            let meta = appendix.file.metadata()?;
            ids.insert((meta.dev(), meta.ino()));
        }
        ids
    } else {
        std::collections::HashSet::new()
    };
    let mut write_members = |out: &mut dyn Write,
                             block_base: u64,
                             tracking: Option<&tarball::volume::Tracking>|
     -> Result<()> {
        let mut appended = 0u64;
        for appendix in &mut appendices {
            appended = appended
                .checked_add(appendix.copy_to(out, tracking, appended)?)
                .context("archive size overflow")?;
        }
        if sources.is_empty() && !interactive_stream {
            mutation::Output::new(out).end_blocks()?;
        } else {
            if append_style == Style::Pax && options.verbose > 0 {
                if let Some(label) = &pax_label {
                    let time = if options.label.is_some() {
                        0
                    } else {
                        label.mtime
                    };
                    labels::print(listing, label, options, time, &Pax::default(), 0)?;
                }
            }
            let mut announce = |entry: &Entry, header: &Header, pax: &Pax, block: u64| {
                let block = (block_base + block).saturating_sub(last_long_fields);
                display(listing, entry, header, pax, options, block).map_err(Into::into)
            };
            let map = |path: &Path, kind| write_name(options, path, kind).map_err(Into::into);
            let mut metadata_error = |error: &AccountRange| {
                eprintln!("xct: {error}");
                errors = true;
            };
            let mut read_failure = |source: &Source, error| {
                read_issues
                    .report(options, source, error)
                    .map_err(Into::into)
            };
            let verbose =
                (options.verbose > 0).then_some(&mut announce as &mut tarball::HeaderVisitor<'_>);
            let settings = CreateSettings {
                style: append_style,
                record_size: None,
                metadata: &options.metadata,
                dumpdirs: None,
                names: NameWriting {
                    map: options.transforms.active().then_some(&map),
                    show_stored: options.show_transformed,
                },
                metadata_error: Some(&mut metadata_error),
                read_failure: Some(&mut read_failure),
                completed_source: options
                    .remove_files
                    .then_some(&mut complete as &mut dyn FnMut(usize)),
                label: None,
            };
            if let Some(inputs) = interactive_inputs.take() {
                tarball::create_streaming(
                    out,
                    inputs.map(|source| source.map_err(xc_core::Error::from)),
                    &Progress::default(),
                    verbose,
                    settings,
                    tracking,
                )?;
            } else {
                tarball::create_tracked(
                    out,
                    &sources,
                    &Progress::default(),
                    verbose,
                    settings,
                    tracking,
                )?;
            }
        }
        Ok(())
    };
    let mut write_suffix = |records: &mut dyn Write,
                            offset: u64,
                            origin: u64,
                            snapshot: Option<&mut mutation::Indexed>|
     -> Result<()> {
        let emit = |target: &mut dyn Write| -> Result<()> {
            let mut out = mutation::Output::at(target, offset);
            if let Some(snapshot) = snapshot {
                snapshot.copy(&mut out, |i| !removed[i])?;
            }
            let blocks = out.blocks_written();
            write_members(&mut out, blocks, None)?;
            out.pad_record_from(options.record_size, origin)
                .map_err(xc_core::Error::into_anyhow)
        };
        if let Some(run) = &checkpoint {
            let size = options.record_size as u64;
            let mut records = run.writer_after_prefix(records, ((offset - origin) % size) as usize);
            emit(&mut records)?;
            records.flush()?;
        } else {
            emit(records)?;
        }
        Ok(())
    };
    let mut remote_readback = None;
    let mut tape_readback = None;
    if let Some(reader) = volume_reader {
        let marker = volume_index
            .as_ref()
            .context("missing multi-volume index")?
            .1;
        let tracking = tarball::volume::Tracking::default();
        let mut writer = reader.into_writer(
            marker,
            append_style,
            &tracking,
            listing,
            volume_protected,
            interactive_media.as_ref(),
        )?;
        write_members(&mut writer, marker / 512, Some(&tracking))?;
        writer.finish()?;
    } else if let Some(conn) = remote {
        let members = remote_index.as_deref().unwrap_or_default();
        let offset = members.last().map_or(0, |member| member.end);
        let mut records = remote::Records::edit(conn, offset)?;
        let offset = records.position();
        write_suffix(&mut records, offset, 0, None)?;
        let connection = records.finish(Filter::None)?;
        if options.verify {
            remote_readback = Some(connection);
        } else {
            connection.finish()?;
        }
    } else if let Some(edit) = tape_edit {
        let offset = edit.marker;
        let (mut records, origin) = edit.begin(options.record_size)?;
        if action == Action::Delete {
            write_suffix(&mut records, 0, origin, index.as_mut())?;
        } else {
            write_suffix(&mut records, offset, origin, None)?;
        }
        let mut written = records.finish(record::Padding::Zeros)?;
        if options.verify {
            written.bytes = written
                .bytes
                .checked_add(origin)
                .context("archive size overflow")?;
            tape_readback = Some(written);
        } else {
            tape::close(written.file).context("closing tape archive")?;
        }
    } else {
        mutation::replace(archive, |file| {
            let mut out = mutation::Output::new(file);
            if let Some(index) = &mut index {
                index.copy(&mut out, |i| !removed.get(i).copied().unwrap_or(false))?;
            }
            let offset = out.blocks_written() * 512;
            write_suffix(file, offset, 0, None)?;
            Ok(!interactive_stream || existing.is_none() || !streamed.borrow().sources.is_empty())
        })?;
    }
    drop(interactive_inputs);
    let streamed = streamed.into_inner();
    let sources = if interactive_stream {
        &streamed.sources
    } else {
        &sources
    };
    let removal = streamed.removal.or(removal);
    errors |= stream_failed.get() && !options.ignore_failed_read;
    errors |= read_issues.failed;
    let verification = if let Some(connection) = remote_readback {
        verify_remote(
            options,
            archive,
            sources,
            listing,
            connection,
            checkpoint.as_ref(),
        )?
    } else if let Some(written) = tape_readback {
        verify_tape(
            options,
            archive,
            sources,
            listing,
            written,
            checkpoint.as_ref(),
        )?
    } else if options.verify && (!interactive_stream || !sources.is_empty()) {
        Verification::compared(verify(
            options,
            archive,
            sources,
            listing,
            checkpoint.as_ref(),
        )?)
    } else {
        Verification::NotRequested
    };
    if let Some(selector) = &mut delete_selection {
        errors |= selector.report_missing(&mut io::stderr().lock())?;
    }
    if let Some(run) = &checkpoint {
        run.finish()?;
    }
    let different = read_issues.changed || verification == Verification::Different;
    check_source_links(options, sources);
    if verification.allows_commit() {
        if let Some(removal) = removal {
            errors |= removal.remove(&options.metadata.atime)?;
        }
    }
    finish_status(errors, different)
}

fn finish_edit_status(errors: bool, different: bool) -> i32 {
    if errors {
        eprintln!("xct: Exiting with failure status due to previous errors");
        2
    } else {
        i32::from(different)
    }
}

struct Appendix {
    file: File,
    len: u64,
    members: Vec<tarball::IndexedMember>,
}

impl Appendix {
    fn open(mut file: File, len: u64, multi_volume: bool) -> Result<Self> {
        let members = if multi_volume {
            // Raw GNU concatenation doesn't register members for rollover.
            // Parse the source before writing, then copy the same bytes
            // with enough state to emit valid continuation prefixes.
            let members = tarball::index_file(
                &mut BufReader::new(&mut file),
                len,
                &Default::default(),
                false,
                true,
            )
            .context("indexing concatenation source for volume rollover")?;
            file.rewind()?;
            members
        } else {
            Vec::new()
        };
        Ok(Self { file, len, members })
    }

    fn copy_to(
        &mut self,
        out: &mut dyn Write,
        tracking: Option<&tarball::volume::Tracking>,
        base: u64,
    ) -> Result<u64> {
        let mut current = 0;
        let mut copy = |bytes: u64, out: &mut dyn Write| -> Result<()> {
            let count = xc_core::copy(&mut (&mut self.file).take(bytes), out)?;
            ensure!(count == bytes, "archive changed while it was being read");
            Ok(())
        };
        if let Some(tracking) = tracking {
            for member in self
                .members
                .iter()
                .filter(|member| !member.global && member.stored_size > 0)
            {
                copy(member.start - current, out)?;
                let data = member.end - member.stored_size.div_ceil(512) * 512;
                let at = |offset: u64| base.checked_add(offset).context("archive size overflow");
                if let Some(mut sparse) = member.sparse {
                    sparse.map_start = at(sparse.map_start)?;
                    sparse.data_start = at(sparse.data_start)?;
                    tracking.write_sparse_body(&member.name, sparse);
                } else {
                    tracking.write_body(
                        &member.name,
                        at(member.start)?,
                        at(data)?,
                        member.stored_size,
                    );
                }
                copy(member.end - member.start, out)?;
                tracking.clear();
                current = member.end;
            }
        }
        copy(self.len - current, out)?;
        let pad = (512 - self.len % 512) % 512;
        out.write_all(&[0; 512][..pad as usize])?;
        self.len.checked_add(pad).context("archive size overflow")
    }
}

fn check_source_links(options: &Options, sources: &[xc_core::entry::Source]) {
    if !options.check_links || options.metadata.hard_dereference {
        return;
    }
    let mut index = HashMap::new();
    let mut groups: Vec<(&Path, u64)> = Vec::new();
    for source in sources {
        let meta = &source.metadata;
        if meta.nlink() < 2 || !matches!(source.entry.kind, Kind::File) {
            continue;
        }
        let group = index.entry((meta.dev(), meta.ino())).or_insert_with(|| {
            let id = groups.len();
            groups.push((&source.entry.path, meta.nlink()));
            id
        });
        groups[*group].1 = groups[*group].1.saturating_sub(1);
    }
    for (path, missing) in groups {
        if missing != 0 {
            eprintln!("xct: Missing links to '{}'.", path.display());
        }
    }
}

fn source_diagnostic(error: &anyhow::Error, options: &Options) {
    if options.ignore_failed_read && !options.warnings.enabled(Warning::FailedRead) {
        return;
    }
    let message = format!("{error:#}");
    let mut message = message.trim_start_matches("./").to_owned();
    if let Some(errno) = xc_core::error::causes(error).find_map(|cause| {
        cause
            .downcast_ref::<io::Error>()
            .and_then(io::Error::raw_os_error)
    }) {
        let suffix = format!(" (os error {errno})");
        if message.ends_with(&suffix) {
            message.truncate(message.len() - suffix.len());
        }
    }
    if options.ignore_failed_read {
        message = message.replacen(": Cannot ", ": Warning: Cannot ", 1);
    }
    eprintln!("xct: {message}");
}

#[derive(Default)]
struct WriteReadIssues {
    seen: bool,
    failed: bool,
    changed: bool,
}

impl WriteReadIssues {
    fn report(&mut self, options: &Options, source: &Source, failure: SourceFailure) -> Result<()> {
        let reason = |error: &io::Error| {
            let text = error.to_string();
            let Some(errno) = error.raw_os_error() else {
                return text;
            };
            text.strip_suffix(&format!(" (os error {errno})"))
                .unwrap_or(&text)
                .to_owned()
        };
        self.seen = true;
        let (message, warn, recoverable_io) = match failure {
            SourceFailure::Open(error) => (format!("Cannot open: {}", reason(&error)), None, true),
            SourceFailure::Stat(error) => (format!("Cannot stat: {}", reason(&error)), None, true),
            SourceFailure::Read {
                error,
                offset,
                requested,
            } => {
                let message = if requested == 0 {
                    format!("Cannot read: {}", reason(&error))
                } else {
                    let unit = if requested == 1 { "byte" } else { "bytes" };
                    format!(
                        "Read error at byte {offset}, while reading {requested} {unit}: {}",
                        reason(&error)
                    )
                };
                (message, None, true)
            }
            SourceFailure::Shrunk(missing) => {
                let unit = if missing == 1 { "byte" } else { "bytes" };
                (
                    format!("File shrank by {missing} {unit}; padding with zeros"),
                    Some(Warning::FileShrank),
                    false,
                )
            }
            SourceFailure::Changed => (
                "file changed as we read it".into(),
                Some(Warning::FileChanged),
                false,
            ),
            SourceFailure::RestoreAtime(error) => {
                (format!("Cannot utime: {}", reason(&error)), None, false)
            }
        };
        let as_warning = recoverable_io && options.ignore_failed_read;
        if warn.is_some() {
            self.changed |= !options.ignore_failed_read;
        } else if !as_warning {
            self.failed = true;
        }
        if warn.is_some_and(|warning| !options.warnings.enabled(warning))
            || as_warning && !options.warnings.enabled(Warning::FailedRead)
        {
            return Ok(());
        }
        let mut err = io::stderr().lock();
        write!(err, "xct: ")?;
        options.quoting.diagnostic(&mut err, &source.entry.path)?;
        if as_warning {
            write!(err, ": Warning")?;
        }
        writeln!(err, ": {message}")?;
        Ok(())
    }
}

struct Selection<'a> {
    options: &'a Options,
    ordered: Option<same_order::Ordered<'a>>,
    patterns: Vec<Pattern>,
    counts: Vec<usize>,
    waiting_for_start: bool,
}

impl<'a> Selection<'a> {
    fn new(options: &'a Options, archive_stdin: bool) -> Result<Self> {
        if options.same_order_in_env.is_some() {
            return Ok(Self {
                options,
                ordered: Some(same_order::Ordered::new(options, archive_stdin)?),
                patterns: Vec::new(),
                counts: Vec::new(),
                waiting_for_start: false,
            });
        }
        let patterns = options
            .members
            .iter()
            .map(|member| {
                Pattern::operand(
                    &member.name,
                    member.matching.resolve(false, member.recursive),
                )
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            options,
            ordered: None,
            patterns,
            counts: vec![0; options.members.len()],
            waiting_for_start: options.starting.is_some(),
        })
    }

    fn select(&mut self, path: &Path, deleting: bool) -> Result<Option<&Path>> {
        if let Some(ordered) = self.ordered.as_mut() {
            return ordered.select(path);
        }
        if self.options.members.is_empty() {
            return Ok(Some(&self.options.directory));
        }
        for (i, operand) in self.options.members.iter().enumerate() {
            if self.waiting_for_start && i != 0 {
                return Ok(None);
            }
            if !self.patterns[i].matches_path(path) {
                continue;
            }
            self.waiting_for_start = false;
            let name = names::member_bytes(&operand.name);
            let bytes = names::member_bytes(path);
            let descendant = operand.recursive && bytes.get(name.len()) == Some(&b'/');
            if deleting || !descendant || self.counts[i] == 0 {
                self.counts[i] = self.counts[i].saturating_add(1);
            }
            let occurrence = if self.options.starting.is_some() && i == 0 {
                0
            } else {
                self.options.occurrence
            };
            return Ok(
                (occurrence == 0 || self.counts[i] == occurrence).then_some(&operand.directory)
            );
        }
        Ok(None)
    }

    fn report_missing(&mut self, err: &mut dyn Write) -> Result<bool> {
        if let Some(ordered) = self.ordered.as_mut() {
            return ordered.report_missing(err);
        }
        let mut missing = false;
        for (i, (operand, count)) in self.options.members.iter().zip(&self.counts).enumerate() {
            let min = if self.options.starting.is_some() && i == 0 {
                1
            } else {
                self.options.occurrence.max(1)
            };
            missing |= self
                .options
                .report_missing_operand(err, operand, *count, min)?;
        }
        Ok(missing)
    }

    fn occurrence_complete_at(&self, entry: &Entry, trailing_slash: bool) -> bool {
        if let Some(ordered) = &self.ordered {
            return ordered.occurrence_complete_at(entry);
        }
        self.options.occurrence != 0
            && !trailing_slash
            && self
                .options
                .members
                .iter()
                .zip(&self.counts)
                .all(|(operand, &count)| {
                    count >= self.options.occurrence
                        && names::member_bytes(&entry.path)
                            .get(names::member_bytes(&operand.name).len())
                            != Some(&b'/')
                })
    }
}

impl Options {
    fn report_missing_operand(
        &self,
        err: &mut dyn Write,
        operand: &Operand,
        count: usize,
        min: usize,
    ) -> io::Result<bool> {
        if count >= min {
            return Ok(false);
        }
        let reason = if count == 0 {
            "Not found in archive"
        } else {
            "Required occurrence not found in archive"
        };
        write!(err, "xct: ")?;
        self.quoting.diagnostic(err, &operand.name)?;
        writeln!(err, ": {reason}")?;
        Ok(true)
    }
}

#[derive(Debug)]
struct ReadDirectoryError(anyhow::Error);

impl std::fmt::Display for ReadDirectoryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for ReadDirectoryError {}

fn unwrap_read_directory_error(error: anyhow::Error) -> anyhow::Error {
    xc_core::error::unwrapped(error)
        .downcast::<ReadDirectoryError>()
        .map_or_else(|other| other, |directory| directory.0)
}

fn read_archive(
    options: &Options,
    action: Action,
    archive: &Path,
    listing: &Listing,
) -> Result<i32> {
    ensure!(
        archive != Path::new("-") || options.stdin_user.is_none(),
        "cannot use stdin as both the archive and the file list"
    );
    let mut out = listing;
    let confirm = Confirm::new(options, archive, action, listing);
    let mut err = io::stderr().lock();
    let mut extractors = HashMap::new();
    let mut checked_directories = std::collections::HashSet::new();
    let mut stdout_output = None::<stdout::Output>;
    let payload_only =
        action == Action::Extract && (options.to_stdout || options.to_command.is_some());
    let mut selector = Selection::new(options, archive == Path::new("-"))?;
    let mut differences = false;
    let mut command_errors = false;
    let mut restore_errors = false;
    let mut warned_contiguous = false;
    let mut decoder = transform::Decoder::default();
    let mut pending_pax_label = None;
    let tracking = options
        .volumes
        .active
        .then(tarball::volume::Tracking::default);
    let stop = std::cell::Cell::new(false);
    let bad_headers = std::cell::Cell::new(false);
    let report = |event: tarball::ReadEvent| -> xc_core::Result<()> {
        use tarball::ReadEvent;
        let line = |text: &str| -> io::Result<()> {
            let mut listing = listing;
            listing.write_all(text.as_bytes())
        };
        match event {
            ReadEvent::Zero(block) => {
                if options.block_number {
                    line(&format!("block {block}: ** Block of NULs **\n"))?;
                }
            }
            ReadEvent::Eof(block) => {
                if !options.ignore_zeros && options.warnings.enabled(Warning::MissingZeroBlocks) {
                    eprintln!("xct: Terminating zero blocks missing at {block}");
                }
                if options.block_number {
                    line(&format!("block {block}: ** End of File **\n"))?;
                }
            }
            ReadEvent::LoneZero(block) => {
                if options.warnings.enabled(Warning::AloneZeroBlock) {
                    eprintln!("xct: A lone zero block at {block}");
                }
            }
            ReadEvent::UnknownKeyword(keyword) => {
                if options.warnings.enabled(Warning::UnknownKeyword) {
                    eprintln!(
                        "xct: Ignoring unknown extended header keyword '{}'",
                        String::from_utf8_lossy(keyword)
                    );
                }
            }
            ReadEvent::Unrecognized => {
                bad_headers.set(true);
                eprintln!("xct: This does not look like a tar archive");
            }
            ReadEvent::Skip(block) => {
                bad_headers.set(true);
                line(&format!("block {block}: "))?;
                eprintln!("xct: Skipping to next header");
            }
        }
        Ok(())
    };
    let events: Option<&tarball::ReadEvents<'_>> = Some(&report);
    let checkpoint = options
        .checkpoint
        .active()
        .then(|| checkpoint::Run::new(options, archive, action, listing))
        .transpose()?;
    let visit = |original: &Entry, header: &Header, pax: &Pax, data: &mut tarball::Payload<'_>| {
        let label = header.entry_type().as_byte() == b'V';
        if let Some(run) = checkpoint
            .as_ref()
            .filter(|_| !label || !options.volumes.active)
        {
            run.set_format(hooks::archive_format(header, pax));
        }
        let block = data.block(action != Action::List);
        let print_members = action == Action::List || options.verbose > 0;
        if label {
            if header.as_ustar().is_some() {
                if print_members {
                    pending_pax_label = Some((original.clone(), header.clone(), pax.clone()));
                }
            } else {
                selector.select(&original.path, false)?;
                if action == Action::Extract
                    && !confirm.ask("extract", without_trailing_slash(&original.path))?
                {
                    return Ok(());
                }
                if print_members {
                    display(out, original, header, &Pax::default(), options, block)?;
                }
            }
            return Ok(());
        }
        let trailing_slash = original.path.as_os_str().as_bytes().ends_with(b"/");
        let directory = selector.select(&original.path, false)?;
        if let Some(directory) =
            directory.filter(|directory| !checked_directories.contains(*directory))
        {
            let name = directory.strip_prefix(".").unwrap_or(directory);
            let open_error =
                |error| anyhow::Error::new(ReadDirectoryError(listing::open_error(name, error)));
            let meta = fs::metadata(directory).map_err(open_error)?;
            if !meta.is_dir() {
                return Err(open_error(io::Error::from_raw_os_error(libc::ENOTDIR)).into());
            }
            checked_directories.insert(directory.to_owned());
        }
        // GNU's reader replaces the effective mtime with the whole-second
        // header value while testing the threshold, even for PAX members.
        let raw_time = if directory.is_some() && options.newer.is_some() {
            Some(tarball::header_timestamp(header)?)
        } else {
            None
        };
        let too_old = raw_time
            .zip(options.newer)
            .is_some_and(|(time, threshold)| time < threshold.time);
        let directory = directory.filter(|_| !too_old && !options.excluded(&original.path));
        let Some(directory) = directory else {
            stop.set(selector.occurrence_complete_at(original, trailing_slash));
            if options.show_omitted_dirs && header.entry_type().is_dir() {
                let name = original.path.as_os_str().as_bytes();
                write!(err, "xct: ")?;
                options.quoting.diagnostic(
                    &mut err,
                    Path::new(OsStr::from_bytes(name.strip_suffix(b"/").unwrap_or(name))),
                )?;
                writeln!(err, ": Omitting")?;
            }
            return Ok(());
        };
        let display_only = action == Action::List || payload_only;
        let mut decoded = (display_only
            || options.transforms.active()
            || options.strip != 0
            || options.show_transformed)
            .then(|| decoder.entry(original, options, display_only, &mut err))
            .transpose()?;
        if trailing_slash
            && matches!(
                header.entry_type(),
                tar::EntryType::Regular | tar::EntryType::Continuous
            )
        {
            decoded.get_or_insert_with(|| original.clone()).kind = Kind::Directory;
        }
        if let Some(time) = raw_time {
            decoded.get_or_insert_with(|| original.clone()).mtime = Some(time);
        }
        let entry = decoded.as_ref().unwrap_or(original);
        let occurrence_entry = if options.same_order_in_env.is_some() {
            original
        } else {
            entry
        };
        if payload_only
            && options.absolute_names.is_none()
            && original
                .path
                .components()
                .any(|part| part == std::path::Component::ParentDir)
        {
            write!(err, "xct: ")?;
            options.quoting.diagnostic(&mut err, &original.path)?;
            writeln!(err, ": Member name contains '..'")?;
            restore_errors = true;
            stop.set(selector.occurrence_complete_at(occurrence_entry, trailing_slash));
            return Ok(());
        }
        if action == Action::Extract
            && entry.path.as_os_str().is_empty()
            && options.top_level.is_none()
        {
            stop.set(selector.occurrence_complete_at(occurrence_entry, trailing_slash));
            return Ok(());
        }
        if action == Action::Extract && confirm.enabled() {
            let name = with_top_level(&entry.path, options.top_level.as_deref());
            if !confirm.ask("extract", without_trailing_slash(&name))? {
                stop.set(selector.occurrence_complete_at(occurrence_entry, trailing_slash));
                return Ok(());
            }
        }
        if let Some((mut entry, header, pax)) = pending_pax_label.take() {
            match tracking
                .as_ref()
                .filter(|tracking| !tracking.initial_volume())
            {
                Some(tracking) => {
                    if let Some(label) = tracking.current_label() {
                        entry.path = label.name.into();
                        entry.mtime =
                            Some(filetime::FileTime::from_unix_time(label.mtime as i64, 0));
                        display(out, &entry, &header, &pax, options, 0)?;
                    }
                }
                None => display(out, &entry, &header, &pax, options, 0)?,
            }
        }
        let display_entry = || {
            let mut display = entry.clone();
            display.path = if options.show_transformed {
                with_top_level(&entry.path, options.top_level.as_deref())
            } else {
                original.path.clone()
            };
            // Selection and transformation work on the directory name
            // without its terminator. Retain the stored marker in reports.
            if trailing_slash && !display.path.as_os_str().as_bytes().ends_with(b"/") {
                display.path.as_mut_os_string().push("/");
            }
            display
        };
        match action {
            Action::List => display(out, &display_entry(), header, pax, options, block)?,
            Action::Extract => {
                if options.verbose > 0 {
                    display(out, &display_entry(), header, pax, options, block)?;
                }
                let regular_fallback;
                let entry = if matches!(entry.kind, Kind::Unsupported)
                    && unknown_extraction_type(header.entry_type())
                {
                    if options.warnings.enabled(Warning::UnknownCast) {
                        write!(err, "xct: ")?;
                        options.quoting.diagnostic(
                            &mut err,
                            &with_top_level(&entry.path, options.top_level.as_deref()),
                        )?;
                        err.write_all(b": Unknown file type '")?;
                        err.write_all(&[header.entry_type().as_byte()])?;
                        writeln!(err, "', extracted as normal file")?;
                    }
                    regular_fallback = Entry {
                        kind: Kind::File,
                        ..entry.clone()
                    };
                    &regular_fallback
                } else {
                    entry
                };
                if options.to_stdout {
                    if matches!(entry.kind, Kind::File) {
                        let failure = match stdout_output.as_mut() {
                            Some(output) => output.member(data)?,
                            None => match stdout::Output::open() {
                                Ok(output) => stdout_output.insert(output).member(data)?,
                                Err(error) => Some(stdout::Failure::Write(error)),
                            },
                        };
                        if let Some(failure) = failure {
                            if options.to_command.is_none() || data.is_sparse() {
                                let name = if data.is_sparse() {
                                    original.path.clone()
                                } else {
                                    with_top_level(&entry.path, options.top_level.as_deref())
                                };
                                report_payload_failure(&mut err, options, &name, failure)?;
                                restore_errors = true;
                            }
                        }
                    }
                } else if let Some(command) = &options.to_command {
                    if matches!(entry.kind, Kind::File) {
                        out.flush()?;
                        command_errors |= hooks::MemberCommand {
                            options,
                            archive,
                            command,
                        }
                        .deliver(
                            &display_with_top(entry, options),
                            header,
                            pax,
                            data,
                            &mut err,
                        )?;
                    }
                } else {
                    if matches!(&entry.kind, Kind::Hardlink(target) if target.as_os_str().is_empty())
                    {
                        let path = with_top_level(&entry.path, options.top_level.as_deref());
                        write!(err, "xct: ")?;
                        options.quoting.diagnostic(&mut err, &path)?;
                        write!(err, ": Cannot hard link to ")?;
                        Quoting::default().prompt_path(&mut err, Path::new(""))?;
                        writeln!(
                            err,
                            ": {}",
                            listing::io_reason(&io::Error::from_raw_os_error(libc::ENOENT))
                        )?;
                        restore_errors = true;
                        stop.set(selector.occurrence_complete_at(occurrence_entry, trailing_slash));
                        return Ok(());
                    }
                    if header.entry_type() == tar::EntryType::Continuous && !warned_contiguous {
                        warned_contiguous = true;
                        if options.warnings.enabled(Warning::ContiguousCast) {
                            writeln!(err, "xct: Extracting contiguous files as regular files")?;
                        }
                    }
                    let extractor = match extractors.entry(directory.to_owned()) {
                        std::collections::hash_map::Entry::Occupied(slot) => slot.into_mut(),
                        std::collections::hash_map::Entry::Vacant(slot) => slot
                            .insert(Extractor::with_policy(directory, options.extract_policy())?),
                    };
                    let restore = options.metadata.attributes.restore(
                        entry,
                        header,
                        pax,
                        options.preserve_owner,
                        options.metadata.numeric_owner,
                    )?;
                    if options.incremental.is_some() && matches!(entry.kind, Kind::Directory) {
                        if let Some(data) = pax.get(b"GNU.dumpdir") {
                            let (root, strip) = extractor.destination();
                            incremental::restore(root, &entry.path, strip, data)?;
                        }
                    }
                    match extractor.restore_entry(entry, data, restore) {
                        Ok(outcome) => {
                            if outcome.newer && options.warnings.enabled(Warning::IgnoreNewer) {
                                let display =
                                    with_top_level(&entry.path, options.top_level.as_deref());
                                writeln!(
                                    err,
                                    "xct: Current '{}' is newer or same age",
                                    display.display()
                                )?;
                            }
                            if outcome.skipped_existing
                                && options.warnings.enabled(Warning::ExistingFile)
                            {
                                let display =
                                    with_top_level(&entry.path, options.top_level.as_deref());
                                writeln!(
                                    err,
                                    "xct: {}: skipping existing file",
                                    display.display()
                                )?;
                            }
                            if let Some((original, saved)) = outcome.backed_up {
                                if options.verbose > 0 {
                                    writeln!(
                                        out,
                                        "Renaming '{}' to '{}'",
                                        original.display(),
                                        saved.display()
                                    )?;
                                }
                            }
                        }
                        Err(error) if error.is::<DestinationError>() => {
                            writeln!(err, "xct: {error}")?;
                            restore_errors = true;
                        }
                        Err(error) => return Err(error),
                    }
                }
            }
            Action::Compare => {
                if options.verbose > 0 {
                    display(out, &display_entry(), header, pax, options, block)?;
                }
                differences |= compare(
                    &display_with_top(entry, options),
                    directory,
                    None,
                    CompareMetadata::new(entry, header, pax, options)?,
                    data,
                    &mut out,
                )?;
            }
            _ => unreachable!(),
        }
        stop.set(selector.occurrence_complete_at(occurrence_entry, trailing_slash));
        Ok(())
    };
    if let Some(tracking) = &tracking {
        let mut reader =
            volumes::Reader::open(options, archive, action, tracking, checkpoint.as_ref())?;
        tarball::visit_options(
            &mut reader as &mut dyn tarball::input::Input,
            tarball::ReadOptions {
                tracking: Some(tracking),
                ignore_zeros: options.ignore_zeros,
                pax: Some(&options.metadata.pax),
                guard_label: options.label.is_some(),
                events,
                recover_headers: options.block_number,
                stop: Some(&stop),
                ..tarball::ReadOptions::default()
            },
            || {},
            visit,
        )
        .map_err(|error| unwrap_read_directory_error(error.into_anyhow()))?;
        reader.finish_read()?;
    } else {
        let seek = options.seek.then_some(options.record_size as u64);
        filters::with_reader(options, archive, options.filter.as_ref(), seek, |input| {
            labels::guard_read(options, input, |input| {
                let settings = tarball::ReadOptions {
                    ignore_zeros: options.ignore_zeros,
                    pax: Some(&options.metadata.pax),
                    guard_label: options.label.is_some(),
                    events,
                    recover_headers: options.block_number,
                    stop: Some(&stop),
                    tracking: None,
                    first_end_block: false,
                };
                if let Some(run) = &checkpoint {
                    tarball::visit_options(run.reader(input), settings, || run.begin_drain(), visit)
                } else {
                    tarball::visit_options(input, settings, || {}, visit)
                }
                .map_err(xc_core::Error::into_anyhow)
            })
        })
        .map_err(unwrap_read_directory_error)?;
    }
    if let Some(run) = &checkpoint {
        run.finish()?;
    }
    for extractor in extractors.into_values() {
        extractor.finish()?;
    }
    if selector.report_missing(&mut err)? || command_errors || restore_errors || bad_headers.get() {
        writeln!(
            err,
            "xct: Exiting with failure status due to previous errors"
        )?;
        Ok(2)
    } else if differences {
        Ok(1)
    } else {
        Ok(0)
    }
}

fn unknown_extraction_type(ty: tar::EntryType) -> bool {
    matches!(ty, tar::EntryType::__Nonexhaustive(byte) if !matches!(byte, b'D' | b'M' | b'V'))
}

fn report_payload_failure(
    err: &mut dyn Write,
    options: &Options,
    name: &Path,
    failure: stdout::Failure,
) -> io::Result<()> {
    write!(err, "xct: ")?;
    options.quoting.diagnostic(err, name)?;
    match failure {
        stdout::Failure::Write(error) => {
            writeln!(err, ": Cannot write: {}", listing::io_reason(&error))
        }
        stdout::Failure::Short { written, expected } => {
            writeln!(err, ": Wrote only {written} of {expected} bytes")
        }
        stdout::Failure::Seek { offset, error } => {
            writeln!(
                err,
                ": Cannot seek to {offset}: {}",
                listing::io_reason(&error)
            )
        }
        stdout::Failure::Truncate(error) => {
            writeln!(err, ": Cannot truncate: {}", listing::io_reason(&error))
        }
    }
}

fn with_top_level(path: &Path, top: Option<&Path>) -> PathBuf {
    let Some(top) = top else {
        return path.to_owned();
    };
    let name = path.as_os_str().as_bytes();
    let skip = name
        .iter()
        .take_while(|&&byte| byte == b'/' || byte == b'.')
        .count();
    let relative = Path::new(OsStr::from_bytes(&name[skip..]));
    if relative.as_os_str().is_empty() {
        top.to_owned()
    } else if relative.starts_with(top) {
        path.to_owned()
    } else {
        top.components()
            .chain(
                path.components()
                    .filter(|part| !matches!(part, std::path::Component::RootDir)),
            )
            .filter(|part| !matches!(part, std::path::Component::CurDir))
            .collect()
    }
}

fn display_with_top(entry: &Entry, options: &Options) -> Entry {
    Entry {
        path: with_top_level(&entry.path, options.top_level.as_deref()),
        ..entry.clone()
    }
}

fn normalized_member(path: &Path) -> &Path {
    path.strip_prefix(".").unwrap_or(path)
}

struct CompareMetadata<'a> {
    dumpdir: Option<&'a [u8]>,
    ownership: Option<(u32, u32)>,
    precise_time: bool,
    absolute_names: bool,
    quoting: &'a Quoting,
    atime: &'a atime::Atime,
}

impl<'a> CompareMetadata<'a> {
    fn new(entry: &Entry, header: &Header, pax: &'a Pax, options: &'a Options) -> Result<Self> {
        Ok(Self {
            dumpdir: pax.get(b"GNU.dumpdir"),
            ownership: matches!(entry.kind, Kind::File)
                .then(|| tarball::archive_owner(header, pax, options.metadata.numeric_owner))
                .transpose()?,
            precise_time: hooks::archive_format(header, pax) == "posix",
            absolute_names: options.absolute_names.is_some(),
            quoting: &options.quoting,
            atime: &options.metadata.atime,
        })
    }
}

fn compare(
    entry: &Entry,
    directory: &Path,
    disk_override: Option<&Path>,
    metadata: CompareMetadata<'_>,
    data: &mut dyn Read,
    output: &mut dyn Write,
) -> Result<bool> {
    let path = if metadata.absolute_names {
        entry.path.clone()
    } else {
        let Some(path) = stripped(&entry.path, 0)? else {
            return Ok(false);
        };
        path
    };
    let path = disk_override.map_or_else(|| directory.join(path), Path::to_path_buf);
    let name = if matches!(entry.kind, Kind::Directory) {
        let raw = entry.path.as_os_str().as_bytes();
        let trimmed = raw
            .strip_suffix(b"/")
            .filter(|name| !name.is_empty())
            .unwrap_or(raw);
        Path::new(OsStr::from_bytes(trimmed))
    } else {
        &entry.path
    };
    let report = |output: &mut dyn Write, reason: &str| -> io::Result<()> {
        metadata.quoting.diagnostic(output, name)?;
        writeln!(output, ": {reason}")
    };
    let metadata_result = if entry.path.as_os_str().is_empty() && disk_override.is_none() {
        // A name erased by --strip-components is not the current directory.
        Err(io::Error::from_raw_os_error(libc::ENOENT))
    } else {
        fs::symlink_metadata(&path)
    };
    let meta = match metadata_result {
        Ok(meta) => meta,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let op = if matches!(entry.kind, Kind::Symlink(_)) {
                "readlink"
            } else {
                "stat"
            };
            let mut err = io::stderr().lock();
            write!(err, "xct: ")?;
            metadata.quoting.diagnostic(&mut err, name)?;
            writeln!(
                err,
                ": Warning: Cannot {op}: {}",
                listing::io_reason(&error)
            )?;
            return Ok(true);
        }
        Err(_) => {
            report(output, "File is missing")?;
            return Ok(true);
        }
    };
    let mut different = false;
    let mut flag = |reason| -> io::Result<()> {
        different = true;
        report(output, reason)
    };
    match &entry.kind {
        Kind::File if meta.is_file() => {
            if entry.mode & 0o7777 != meta.mode() & 0o7777 {
                flag("Mode differs")?;
            }
            if let Some((uid, gid)) = metadata.ownership {
                if uid != meta.uid() {
                    flag("Uid differs")?;
                }
                if gid != meta.gid() {
                    flag("Gid differs")?;
                }
            }
            if entry.mtime.is_some_and(|mtime| {
                mtime.unix_seconds() != meta.mtime()
                    || (metadata.precise_time
                        && i64::from(mtime.nanoseconds()) != meta.mtime_nsec())
            }) {
                flag("Mod time differs")?;
            }
            if entry.size != meta.len() {
                flag("Size differs")?;
            } else {
                let mut file = BufReader::new(
                    metadata
                        .atime
                        .mode
                        .open(&path, libc::O_NONBLOCK | libc::O_NOFOLLOW)?,
                );
                let mut archive_buf = [0u8; 64 * 1024];
                let mut file_buf = [0u8; 64 * 1024];
                let mut remaining = entry.size;
                while remaining > 0 {
                    let n = remaining.min(archive_buf.len() as u64) as usize;
                    data.read_exact(&mut archive_buf[..n])?;
                    file.read_exact(&mut file_buf[..n])?;
                    if archive_buf[..n] != file_buf[..n] {
                        flag("Contents differ")?;
                        break;
                    }
                    remaining -= n as u64;
                }
                if entry.size > 0 {
                    metadata
                        .atime
                        .restore_file(file.get_ref(), &meta, true)
                        .with_context(|| format!("{}: Cannot utime", path.display()))?;
                }
            }
        }
        Kind::Directory if meta.is_dir() => {
            if let Some(dumpdir) = metadata.dumpdir {
                if !incremental::contents_match(&path, dumpdir, metadata.atime.mode)? {
                    flag("Contents differ")?;
                }
            }
            if entry.mode & 0o7777 != meta.mode() & 0o7777 {
                flag("Mode differs")?;
            }
        }
        Kind::Symlink(target) if meta.is_symlink() => {
            if fs::read_link(path)? != *target {
                flag("Symlink differs")?;
            }
        }
        Kind::Hardlink(target) if meta.is_file() => {
            let target = if metadata.absolute_names {
                target.clone()
            } else {
                stripped(target, 0)?.context("missing hardlink target")?
            };
            if !fs::metadata(directory.join(target))
                .is_ok_and(|m| m.dev() == meta.dev() && m.ino() == meta.ino())
            {
                flag("Not linked")?;
            }
        }
        _ => flag("File type differs")?,
    }
    Ok(different)
}

fn verify(
    options: &Options,
    archive: &Path,
    sources: &[xc_core::entry::Source],
    listing: &Listing,
    checkpoint: Option<&checkpoint::Run<'_>>,
) -> Result<bool> {
    let input = xc_core::open_input(archive)?;
    let block_base = fs::metadata(archive)?.len() / 512;
    verify_input(options, sources, listing, input, block_base, checkpoint)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Verification {
    NotRequested,
    Matched,
    Different,
    Unavailable,
}

impl Verification {
    fn compared(different: bool) -> Self {
        if different {
            Self::Different
        } else {
            Self::Matched
        }
    }

    fn allows_commit(self) -> bool {
        matches!(self, Self::NotRequested | Self::Matched)
    }
}

fn verify_remote(
    options: &Options,
    archive: &Path,
    sources: &[Source],
    listing: &Listing,
    mut connection: remote::Remote,
    checkpoint: Option<&checkpoint::Run<'_>>,
) -> Result<Verification> {
    let block_base = connection.position() / 512;
    if let Err(error) = connection.rewind_for_verify() {
        if !connection.refused_seek(&error) {
            return Err(error).context("rewinding remote archive for verification");
        }
        report_verify_position_failure(options, archive, &error)?;
        connection.finish()?;
        return Ok(Verification::Unavailable);
    }
    let input = BufReader::with_capacity(options.record_size, &mut connection);
    let verified = verify_input(options, sources, listing, input, block_base, checkpoint);
    let closed = connection.finish();
    let different = verified?;
    closed?;
    Ok(Verification::compared(different))
}

fn verify_tape(
    options: &Options,
    archive: &Path,
    sources: &[Source],
    listing: &Listing,
    mut written: tape::Written,
    checkpoint: Option<&checkpoint::Run<'_>>,
) -> Result<Verification> {
    if let Err(error) = written.position_for_verify() {
        report_verify_position_failure(options, archive, &error)?;
        tape::close(written.file).context("closing unverified tape archive")?;
        return Ok(Verification::Unavailable);
    }
    let mut input = tape::Reader::new(&mut written.file, options.record_size)?;
    let verified = verify_input(
        options,
        sources,
        listing,
        &mut input,
        written.bytes / 512,
        checkpoint,
    );
    let read = input.bytes_read();
    let closed = tape::close(written.file);
    let different = verified?;
    closed.context("closing verified tape archive")?;
    ensure!(
        read == written.bytes,
        "VERIFY FAILURE: read {read} tape bytes after writing {}",
        written.bytes
    );
    Ok(Verification::compared(different))
}

fn report_verify_position_failure(
    options: &Options,
    archive: &Path,
    error: &io::Error,
) -> Result<()> {
    let mut err = io::stderr().lock();
    write!(err, "xct: ")?;
    options.quoting.diagnostic(&mut err, archive)?;
    writeln!(err, ": Warning: Cannot seek: {}", listing::io_reason(error))?;
    Ok(())
}

fn verify_input(
    options: &Options,
    sources: &[Source],
    listing: &Listing,
    input: impl Read,
    block_base: u64,
    checkpoint: Option<&checkpoint::Run<'_>>,
) -> Result<bool> {
    if options.transforms.active() {
        eprintln!("xct: Archive contains transformed file names.");
        eprintln!("xct: Verification may fail to locate original files.");
    }
    let disk: HashMap<_, _> = sources
        .iter()
        .map(|s| (normalized_member(&s.entry.path), s.disk.as_path()))
        .collect();
    let mut out = listing;
    let mut different = false;
    let mut pending_pax_label = None;
    let events = |event: tarball::ReadEvent<'_>| -> xc_core::Result<()> {
        match event {
            tarball::ReadEvent::Eof(_) => {
                Err(anyhow::anyhow!("VERIFY FAILURE: archive ended before its end markers").into())
            }
            tarball::ReadEvent::LoneZero(_) => {
                Err(anyhow::anyhow!("VERIFY FAILURE: missing second end-of-archive block").into())
            }
            _ => Ok(()),
        }
    };
    let mut input = VerifyInput(input);
    let mut records;
    let input: &mut dyn tarball::input::Input = if let Some(run) = checkpoint {
        records = run.reader(&mut input);
        &mut records
    } else {
        &mut input
    };
    tarball::visit_options(
        input,
        tarball::ReadOptions {
            pax: Some(&options.metadata.pax),
            events: Some(&events),
            ..tarball::ReadOptions::default()
        },
        || {},
        |entry, header, pax, data| {
            let block = block_base + data.block(true);
            if header.entry_type().as_byte() == b'V' {
                if options.verbose > 0 {
                    if header.as_ustar().is_some() {
                        pending_pax_label = Some((entry.clone(), header.clone(), pax.clone()));
                    } else {
                        write!(out, "Verify ")?;
                        display(out, entry, header, &Pax::default(), options, block)?;
                    }
                }
                return Ok(());
            }
            if options.verbose > 0 {
                write!(out, "Verify ")?;
                if let Some((label, header, pax)) = pending_pax_label.take() {
                    display(out, &label, &header, &pax, options, 0)?;
                }
                display(out, entry, header, pax, options, block)?;
            }
            let path = normalized_member(&entry.path);
            different |= compare(
                entry,
                Path::new("."),
                disk.get(path).copied(),
                CompareMetadata {
                    dumpdir: None,
                    ..CompareMetadata::new(entry, header, pax, options)?
                },
                data,
                &mut out,
            )?;
            Ok(())
        },
    )?;
    Ok(different)
}

struct VerifyInput<R>(R);

impl<R: Read> Read for VerifyInput<R> {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        self.0.read(output)
    }
}

impl<R: Read> tarball::input::Input for VerifyInput<R> {
    fn drain_after_read(&self) -> bool {
        false
    }
}

fn display(
    mut out: &Listing,
    entry: &Entry,
    header: &Header,
    pax: &Pax,
    options: &Options,
    block: u64,
) -> Result<()> {
    if options.block_number {
        write!(out, "block {block}: ")?;
    }
    let details = options.verbose >= 2;
    if details {
        let numeric = |key: &[u8], stored: io::Result<u64>| -> io::Result<String> {
            if let Some(text) = pax
                .get(key)
                .and_then(|value| std::str::from_utf8(value).ok())
            {
                if let Ok(id) = text.parse::<u64>() {
                    return Ok(id.to_string());
                }
            }
            Ok(stored?.to_string())
        };
        let user = numeric(b"uid", header.uid())?;
        let group = numeric(b"gid", header.gid())?;
        let lookup = |keyword: &[u8], value: Option<&[u8]>, fallback: String| {
            if options.metadata.numeric_owner {
                return fallback.into_bytes();
            }
            pax.get(keyword)
                .or(value)
                .filter(|name| !name.is_empty())
                .map_or_else(|| fallback.into_bytes(), <[u8]>::to_vec)
        };
        let label = header.entry_type().as_byte() == b'V';
        let user = lookup(
            b"uname",
            (!label).then(|| header.username_bytes()).flatten(),
            user,
        );
        let group = lookup(
            b"gname",
            (!label).then(|| header.groupname_bytes()).flatten(),
            group,
        );
        let marker = options
            .metadata
            .attributes
            .listing_marker(pax)
            .map_or_else(String::new, |ch| ch.to_string());
        let ty = header.entry_type();
        let permissions = if label {
            "V---------".to_owned()
        } else {
            permissions(entry, ty)
        };
        let size = if matches!(ty, tar::EntryType::Char | tar::EntryType::Block) {
            format!(
                "{},{}",
                header.device_major()?.unwrap_or(0),
                header.device_minor()?.unwrap_or(0)
            )
        } else {
            entry.size.to_string()
        };
        let date = format_date(entry.mtime, options.full_time, options.utc);
        let (size_width, date_width) =
            out.member_widths(user.len() + group.len(), size.len(), date.len());
        write!(out, "{permissions}{marker} ")?;
        out.write_all(&user)?;
        out.write_all(b"/")?;
        out.write_all(&group)?;
        write!(out, " {size:>size_width$} {date:<date_width$} ")?;
    }
    // Writers append the directory marker to the path on disk. When
    // reading, display exactly what the archive stored, even without it.
    let writing = matches!(
        options.action,
        Some(Action::Create | Action::Append | Action::Update)
    );
    options.quoting.member(
        &mut out,
        &entry.path,
        writing && matches!(entry.kind, Kind::Directory),
    )?;
    if details {
        if header.entry_type().as_byte() == b'V' {
            out.write_all(b"--Volume Header--")?;
        }
        match &entry.kind {
            Kind::Symlink(target) => {
                out.write_all(b" -> ")?;
                options.quoting.member(&mut out, target, false)?;
            }
            Kind::Hardlink(target) => {
                out.write_all(b" link to ")?;
                options.quoting.member(&mut out, target, false)?;
            }
            Kind::Unsupported if unknown_extraction_type(header.entry_type()) => {
                out.write_all(b" unknown file type ")?;
                let byte = [header.entry_type().as_byte()];
                Quoting::default().prompt_path(&mut out, Path::new(OsStr::from_bytes(&byte)))?;
            }
            _ => {}
        }
    }
    writeln!(out)?;
    if options.verbose >= 3 {
        options.metadata.attributes.list_details(&mut out, pax)?;
        if options.incremental.is_some()
            && options.action == Some(Action::List)
            && matches!(entry.kind, Kind::Directory)
        {
            if let Some(data) = pax.get(b"GNU.dumpdir") {
                incremental::display(&mut out, data)?;
            }
        }
    }
    Ok(())
}

fn permissions(entry: &Entry, ty: tar::EntryType) -> String {
    let kind = match (ty, &entry.kind) {
        (tar::EntryType::Char, _) => 'c',
        (tar::EntryType::Block, _) => 'b',
        (tar::EntryType::Fifo, _) => 'p',
        (tar::EntryType::Continuous, _) => 'C',
        (tar::EntryType::__Nonexhaustive(b'M'), _) => 'M',
        (_, kind) => match kind {
            Kind::Directory => 'd',
            Kind::Symlink(_) => 'l',
            Kind::Hardlink(_) => 'h',
            Kind::Unsupported => '?',
            Kind::File => '-',
        },
    };
    let mut result = String::from(kind);
    for shift in [6, 3, 0] {
        let bits = entry.mode >> shift;
        result.push(if bits & 4 != 0 { 'r' } else { '-' });
        result.push(if bits & 2 != 0 { 'w' } else { '-' });
        let special = (entry.mode >> (9 + shift / 3)) & 1 != 0;
        result.push(match (special, shift, bits & 1 != 0) {
            (true, 0, true) => 't',
            (true, 0, false) => 'T',
            (true, _, true) => 's',
            (true, _, false) => 'S',
            (false, _, true) => 'x',
            _ => '-',
        });
    }
    result
}

fn format_date(stamp: Option<filetime::FileTime>, full: bool, utc: bool) -> String {
    let (mut seconds, mut nanos) =
        stamp.map_or((0, 0), |time| (time.unix_seconds(), time.nanoseconds()));
    // GNU tar displays negative fractional times using the seconds truncated
    // toward zero. The signed value itself remains intact for extraction.
    if seconds < 0 && nanos != 0 {
        seconds += 1;
        nanos = 1_000_000_000 - nanos;
    }
    let seconds = seconds as libc::time_t;
    let mut result = [0; 32];
    let format = if full {
        c"%Y-%m-%d %H:%M:%S"
    } else {
        c"%Y-%m-%d %H:%M"
    };
    // SAFETY: libc receives initialized pointers to local storage and a static C format string.
    let rendered = unsafe {
        let mut tm = std::mem::zeroed::<libc::tm>();
        let converted = if utc {
            libc::gmtime_r(&seconds, &mut tm)
        } else {
            libc::localtime_r(&seconds, &mut tm)
        };
        if converted.is_null()
            || libc::strftime(result.as_mut_ptr(), result.len(), format.as_ptr(), &tm) == 0
        {
            None
        } else {
            Some(
                CStr::from_ptr(result.as_ptr())
                    .to_string_lossy()
                    .into_owned(),
            )
        }
    };
    let mut date = rendered.unwrap_or_else(|| seconds.to_string());
    if full && nanos > 0 {
        let fraction = format!("{nanos:09}");
        date.push('.');
        date.push_str(fraction.trim_end_matches('0'));
    }
    date
}
