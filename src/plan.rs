use crate::cli::{Cli, CodecFlag};
use crate::error::Error;
use crate::format::{Codec, Container, Format};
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
    pub force: bool,
    pub verbose: u8,
    pub quiet: bool,
    pub exclude: Vec<String>,
    pub exclude_from: Vec<PathBuf>,
    pub directory: Option<PathBuf>,
    pub dereference: bool,
    pub strip_components: u32,
    pub dry_run: bool,
    pub remove: bool,
    pub stats: Option<String>,
    pub warnings: Vec<String>,
    pub entry_count: Option<u64>,
    pub normalized_argv: Vec<OsString>,
    pub buf_size: usize,
    pub sink: Sink,
    pub source_mode: SourceMode,
    pub memory_cache: Option<Arc<HashMap<PathBuf, Vec<u8>>>>,
}

impl Job {
    pub fn from_cli(cli: Cli, normalized_argv: Vec<OsString>) -> Result<Self, Error> {
        let mut mode = if cli.extract {
            Mode::Extract
        } else if cli.list {
            Mode::List
        } else if cli.test {
            Mode::Test
        } else {
            Mode::Create
        };
        let codec_flag = cli.codec_flag();

        // unar-style: a lone positional that looks like an archive is extract,
        // unless the user passed -c explicitly.
        if mode == Mode::Create
            && !cli.create
            && cli.paths.len() == 1
            && Format::looks_like_archive(&cli.paths[0])
        {
            mode = Mode::Extract;
        }

        if cli.remove && mode != Mode::Create {
            return Err(Error::usage(
                "--remove is only valid when creating an archive",
            ));
        }

        let kind = match mode {
            Mode::Create => {
                if cli.paths.len() < 2 {
                    if cli.paths.len() == 1 {
                        return Err(Error::usage(format!(
                            "missing destination (the last argument is the archive to write)\n  \
                             did you mean `xc -x {}` to extract?",
                            cli.paths[0].display()
                        )));
                    }
                    return Err(Error::usage(
                        "create requires SOURCE... DEST (the last argument is the archive)",
                    ));
                }
                let mut paths = cli.paths;
                let dest = paths.pop().expect("len >= 2");
                let sources = paths;
                if sources.iter().any(|s| s == &dest) {
                    return Err(Error::usage(format!(
                        "destination '{}' is also listed as a source",
                        dest.display()
                    )));
                }
                if !cli.force
                    && sources
                        .iter()
                        .any(|s| dest_lives_inside_source(dest.as_path(), s))
                {
                    return Err(Error::usage(format!(
                        "destination '{}' lives inside a source directory; \
                         that would include the archive in itself (pass --force to override)",
                        dest.display()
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
        let (container, codec) = resolve_format(codec_flag, &kind, &mut warnings)?;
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

        let threads_requested = cli.threads;
        let threads = resolve_threads(threads_requested);
        let buf_size = resolve_buf_size(cli.buf_size.as_ref())?;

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

        let entry_count = match &kind {
            Kind::Create { sources, .. } => count_entries(sources),
            _ => None,
        };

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
            force: cli.force,
            verbose: cli.verbose,
            quiet: cli.quiet,
            exclude: cli.exclude,
            exclude_from: cli.exclude_from,
            directory: cli.directory,
            dereference: cli.dereference,
            strip_components: cli.strip_components,
            dry_run: cli.dry_run,
            remove: cli.remove,
            stats: cli.stats,
            warnings,
            entry_count,
            normalized_argv,
            buf_size,
            sink: Sink::File,
            source_mode: SourceMode::Warm,
            memory_cache: None,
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
        if self.codec == Codec::Gzip {
            writeln!(w, "threads:   1 (gzip ignores -T)")?;
        } else if self.threads_requested == 0 {
            writeln!(w, "threads:   {} (requested 0, all cores)", self.threads)?;
        } else {
            writeln!(w, "threads:   {}", self.threads)?;
        }
        if let Some(n) = self.long {
            writeln!(w, "long:      {n}")?;
        }
        if self.ultra {
            writeln!(w, "ultra:     true")?;
        }
        writeln!(
            w,
            "buf_size:  {} ({} bytes)",
            crate::stats::fmt_bytes(self.buf_size as u64),
            self.buf_size
        )?;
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
            }
            Kind::Extract { archive, dest_dir } => {
                writeln!(w, "archive:   {}", archive.display())?;
                writeln!(w, "dest:      {}", dest_dir.display())?;
            }
            Kind::List { archive } | Kind::Test { archive } => {
                writeln!(w, "archive:   {}", archive.display())?;
            }
        }
        if let Some(n) = self.entry_count {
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
        if self.force {
            writeln!(w, "force:     true")?;
        }
        if self.verbose > 0 {
            writeln!(w, "verbose:   {}", self.verbose)?;
        }
        if self.quiet {
            writeln!(w, "quiet:     true")?;
        }
        if self.dereference {
            writeln!(w, "deref:     true")?;
        }
        if self.strip_components > 0 {
            writeln!(w, "strip:     {}", self.strip_components)?;
        }
        if self.remove {
            writeln!(w, "remove:    true")?;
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

    /// `-q` suppresses per-entry logging.
    pub fn verbosity(&self) -> u8 {
        if self.quiet { 0 } else { self.verbose }
    }

    pub fn tuning(&self) -> crate::codec::Tuning {
        crate::codec::Tuning {
            level: self.level,
            threads: self.threads,
            long: self.long,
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
                },
            )?;
            let (total, _) = crate::source::summarize_walked(&walked);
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
            force: true,
            verbose: 0,
            quiet: true,
            exclude: bench.exclude,
            exclude_from: bench.exclude_from,
            directory: None,
            dereference: bench.dereference,
            strip_components: 0,
            dry_run: false,
            remove: false,
            stats: bench.stats,
            warnings,
            entry_count,
            normalized_argv,
            buf_size,
            sink,
            source_mode,
            memory_cache,
        })
    }
}

pub(crate) fn resolve_format(
    flag: Option<CodecFlag>,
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

    if let (Some(flag), Some(inf)) = (flag, inferred) {
        let flag_desc = match flag {
            CodecFlag::Zstd => "zstd",
            CodecFlag::Gzip => "gzip",
            CodecFlag::Xz => "xz",
            CodecFlag::SevenZ => "7z",
            CodecFlag::Tar => "tar",
        };
        let mismatch = match flag {
            CodecFlag::Zstd => inf.codec != Codec::Zstd,
            CodecFlag::Gzip => inf.codec != Codec::Gzip,
            CodecFlag::Xz => inf.codec != Codec::Xz,
            CodecFlag::SevenZ => inf.container != Container::SevenZ,
            CodecFlag::Tar => inf.container != Container::Tar || inf.codec != Codec::None,
        };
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
                        "cannot infer codec from '{name}'; pass --zstd, --gzip, --xz, --7z, or --tar"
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

pub(crate) fn resolve_level(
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
        Codec::Gzip => (1, 9),
        Codec::Xz | Codec::None => (0, 9),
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

pub(crate) fn resolve_threads(requested: u32) -> u32 {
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
    fn single_positional_suggests_extract() {
        let msg = plan_err(&["xc", "folder"]);
        assert!(msg.contains("xc -x folder"), "{msg}");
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
    fn one_arg_archive_is_extract() {
        let job = plan(&["xc", "backup.tar.zst", "--dry-run"]);
        assert_eq!(job.mode, Mode::Extract);
        match &job.kind {
            Kind::Extract { archive, dest_dir } => {
                assert_eq!(archive, &PathBuf::from("backup.tar.zst"));
                assert_eq!(dest_dir, &PathBuf::from("."));
            }
            other => panic!("unexpected kind: {other:?}"),
        }
    }

    #[test]
    fn explicit_create_one_arg_still_errors() {
        let msg = plan_err(&["xc", "-c", "backup.tar.zst"]);
        assert!(msg.contains("missing destination"), "{msg}");
    }
}
