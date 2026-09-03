mod archive;
mod argv;
mod backup;
mod bench;
mod cli;
mod codec;
mod corpus;
mod environment;
mod error;
mod format;
mod links;
mod manifest;
mod password;
mod plan;
mod profile;
mod progress;
mod selection;
mod source;
mod sparse;
mod stats;

use clap::Parser;
use error::Error;
use std::ffi::OsString;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(Error::Clap(e)) => {
            let code = clap_exit_code(&e);
            let _ = e.print();
            print_clap_guidance(&e);
            ExitCode::from(code)
        }
        Err(e) => {
            eprintln!("xc: {e}");
            ExitCode::from(e.exit_code() as u8)
        }
    }
}

fn run() -> Result<u8, Error> {
    let raw: Vec<_> = std::env::args_os().collect();
    let normalized = argv::normalize(raw)?;
    if is_examples_help(&normalized) {
        print_examples_help();
        return Ok(0);
    }
    let mut cli = cli::Cli::try_parse_from(&normalized).map_err(Error::Clap)?;
    if let Some(cmd) = cli.command.take() {
        match cmd {
            cli::Command::Pack(pack) => return run_pack(pack),
            cli::Command::Unpack(unpack) => return run_unpack(unpack),
            cli::Command::Check(check) => return run_check(check),
            cli::Command::Bench(b) => return bench::run(b, normalized),
            cli::Command::Info(info) => {
                return archive::info(
                    &info.archive,
                    info.format.map(|format| {
                        let (container, codec) = format.format();
                        format::Format { container, codec }
                    }),
                    info.json,
                    plan::resolve_progress(info.progress, info.noprogress, false)?,
                )
                .map(|_| 0);
            }
            cli::Command::List(list) => {
                return archive::list_format(
                    &list.archive,
                    list.archive_format.map(|format| {
                        let (container, codec) = format.format();
                        format::Format { container, codec }
                    }),
                    list.format,
                    plan::resolve_progress(list.progress, list.noprogress, false)?,
                )
                .map(|_| 0);
            }
            cli::Command::Backup(backup) => return backup::run(backup),
            cli::Command::Restore(restore) => return backup::restore(restore),
        }
    }
    let job = plan::Job::from_cli(cli, normalized)?;
    if job.dry_run {
        archive::dry_run(&job)?;
        if job.dry_run_json {
            job.write_json_plan(std::io::stderr())?;
        } else {
            job.write_plan(std::io::stderr())?;
        }
        return Ok(0);
    }
    if !job.quiet {
        for w in &job.warnings {
            eprintln!("xc: warning: {w}");
        }
    }
    // U4: the receipt is a result, not animation, so it survives a pipe; only
    // `-q` silences it. The plan line stays interactive, because it exists to
    // tell a waiting person what is about to happen.
    let interactive = !job.quiet && std::io::stderr().is_terminal();
    let started = (!job.quiet).then(Instant::now);
    if interactive {
        eprintln!("xc: {}", stats::job_preflight(&job));
    }
    // Stats: wall (monotonic Instant) + getrusage(RUSAGE_SELF) for threads.
    // Zero-cost when flag absent: only capture if requested.
    // B2: for create, also gather logical input bytes (sum of file sizes),
    // archive bytes, ratio (3 s.f.), throughput, entries split.
    // B4: per-phase breakdown is returned from archive::create when
    // `job.stats == Some("phases")`; overhead is Instant only and <1% on
    // many-small when flag absent.
    let snap = job.stats.is_some().then(stats::Snapshot::capture);
    let mut read_summary = archive::ReadSummary::default();
    let (outcome, phases, io_summary, _output) = match job.mode {
        plan::Mode::Create => {
            let (o, p, io, ab) = archive::create(&job)?;
            (o, p, io, ab)
        }
        plan::Mode::Extract => (
            archive::extract_measured(&job, &mut read_summary)?,
            None,
            None,
            Default::default(),
        ),
        plan::Mode::List => (archive::list(&job)?, None, None, Default::default()),
        plan::Mode::Test => {
            let result = archive::test_archive_measured(&job, &mut read_summary);
            if job.dry_run_json {
                match &result {
                    Ok(_) => println!(
                        "{{\"schema_version\":\"xc.manifest.verify.v1\",\"status\":\"ok\",\"content_hash\":\"verified\",\"signature\":\"{}\"}}",
                        if job.manifest_public_key.is_some() || job.require_signature {
                            "verified"
                        } else {
                            "not_requested"
                        }
                    ),
                    Err(error) => println!(
                        "{{\"schema_version\":\"xc.manifest.verify.v1\",\"status\":\"failed\",\"content_hash\":\"failed_or_unavailable\",\"signature\":\"{}\",\"error\":{}}}",
                        if job.manifest_public_key.is_some() || job.require_signature {
                            "failed"
                        } else {
                            "not_requested"
                        },
                        serde_json::to_string(&error.to_string())
                            .unwrap_or_else(|_| "\"verification failed\"".to_string())
                    ),
                }
            }
            (result?, None, None, Default::default())
        }
    };
    if let Some(s) = snap {
        let st = s.elapsed();
        stats::print_stats(&st);
        if let Some((logical, counts)) = io_summary {
            // Archive bytes for create is the dest file size; for other modes
            // we skip B2 io line (B2 throughput is defined for create).
            if let plan::Kind::Create { dest, .. } = &job.kind
                && let Ok(meta) = std::fs::metadata(dest)
            {
                let archive_bytes = meta.len();
                let io = stats::IoInfo::new(logical, archive_bytes, st.wall, counts);
                stats::print_io_stats(&io);
            }
        }
        // B4: per-phase breakdown at pipeline boundaries, not sampled.
        if let Some(p) = phases
            && !p.is_empty()
        {
            stats::print_phases(&p, st.wall);
        }
    }
    if let Some(started) = started {
        let receipt = stats::Receipt {
            input: io_summary,
            read: read_summary,
            skipped: match &outcome {
                archive::Outcome::Success => None,
                archive::Outcome::Partial { skipped } => Some(*skipped),
            },
        };
        eprintln!(
            "xc: {}",
            stats::job_receipt(&job, started.elapsed(), &receipt)
        );
    }
    map_outcome(outcome)
}

/// The job surfaces re-enter through classic argv, so a mode has to survive the
/// round trip as text.
fn progress_mode_name(mode: cli::ProgressMode) -> &'static str {
    match mode {
        cli::ProgressMode::Auto => "auto",
        cli::ProgressMode::Bar => "bar",
        cli::ProgressMode::Plain => "plain",
        cli::ProgressMode::Off => "off",
    }
}

fn run_pack(pack: cli::PackCli) -> Result<u8, Error> {
    let mut sources = pack.sources;
    // A recognized archive suffix makes the final positional path an
    // unambiguous destination, while preserving `xc pack one two` for two
    // sources. `--output` remains the escape hatch for arbitrary destination
    // names or a source whose name looks like an archive.
    let positional_output = if pack.output.is_none()
        && sources.len() >= 2
        && sources
            .last()
            .is_some_and(|path| profile_format_from_path(path).is_some())
    {
        sources.pop()
    } else {
        None
    };
    let requested_output = pack.output.or(positional_output);
    let profile =
        profile::Profile::parse(&pack.profile).map_err(|error| Error::usage(error.to_string()))?;
    let explicit_format = pack.format.map(profile_format_from_cli);
    let output_suffix = requested_output
        .as_deref()
        .and_then(profile_format_from_path)
        .map(|format| format.as_str());
    let resolved = profile::resolve(profile::ResolveRequest {
        profile,
        format: explicit_format,
        output_suffix,
        level: pack.level.map(|level| level as i32),
        threads: pack.threads,
    })
    .map_err(|error| Error::usage(error.to_string()))?;
    let output = requested_output
        .clone()
        .unwrap_or_else(|| inferred_pack_output(&sources, resolved.format()));
    let missing_sources: Vec<_> = sources
        .iter()
        .filter(|source| source.as_path() != Path::new("-") && !source.exists())
        .collect();
    if !missing_sources.is_empty() {
        return Err(Error::usage(format!(
            "source path{} {} not found; correct the path, or use `xc unpack ARCHIVE` when you meant to restore\n  pack: `xc pack SOURCE --output {}`",
            if missing_sources.len() == 1 { "" } else { "s" },
            missing_sources
                .iter()
                .map(|source| format!("'{}'", source.display()))
                .collect::<Vec<_>>()
                .join(", "),
            output.display(),
        )));
    }
    if sources.len() == 1
        && crate::format::Format::looks_like_archive(&sources[0])
        && !crate::format::Format::looks_like_archive(&output)
    {
        return Err(Error::usage(format!(
            "'{}' looks like an archive and '{}' does not; this may be a reversed restore\n  unpack: `xc unpack {} --output {}`\n  pack anyway: `xc pack {} --output {}.tar.zst`",
            sources[0].display(),
            output.display(),
            sources[0].display(),
            output.display(),
            sources[0].display(),
            output.display(),
        )));
    }
    if profile_format_is_raw(resolved.format()) && sources.len() != 1 {
        return Err(Error::usage(
            "raw compression packs exactly one file; choose a tar.* format to pack multiple sources",
        ));
    }
    if pack.explain {
        print_profile_explanation(&resolved);
    }
    if requested_output.is_none() && output.exists() {
        return Err(collision_error(
            &output,
            format!(
                "xc pack {} --output {}",
                format_sources(&sources),
                output.display()
            ),
        ));
    }
    if sources.iter().any(|source| source == &output) {
        return Err(Error::usage(format!(
            "pack output '{}' is also a source; choose another --output PATH",
            output.display()
        )));
    }

    let mut args = vec![OsString::from("xc"), OsString::from("--create")];
    args.push(OsString::from(profile_format_flag(resolved.format())?));
    if pack.force {
        args.push(OsString::from("--force"));
    }
    if let Some(level) = resolved.level() {
        args.extend([OsString::from("--level"), OsString::from(level.to_string())]);
    }
    args.extend([
        OsString::from("--threads"),
        OsString::from(resolved.threads().to_string()),
    ]);
    if pack.xattrs {
        args.push(OsString::from("--xattrs"));
    }
    if pack.dry_run {
        args.push(OsString::from("--dry-run"));
    }
    if pack.quiet {
        args.push(OsString::from("--quiet"));
    }
    if let Some(mode) = pack.progress {
        args.push(OsString::from("--progress"));
        args.push(OsString::from(progress_mode_name(mode)));
    }
    if pack.noprogress {
        args.push(OsString::from("--noprogress"));
    }
    for _ in 0..pack.verbose {
        args.push(OsString::from("--verbose"));
    }
    for exclude in pack.exclude {
        args.extend([OsString::from("--exclude"), OsString::from(exclude)]);
    }
    args.push(OsString::from("--"));
    args.extend(sources.into_iter().map(OsString::from));
    args.push(OsString::from(output));
    run_legacy(args)
}

fn run_check(check: cli::CheckCli) -> Result<u8, Error> {
    let mut args = vec![OsString::from("xc"), OsString::from("--test")];
    if check.json {
        args.push(OsString::from("--json"));
    }
    if check.quiet {
        args.push(OsString::from("--quiet"));
    }
    if let Some(mode) = check.progress {
        args.push(OsString::from("--progress"));
        args.push(OsString::from(progress_mode_name(mode)));
    }
    if check.noprogress {
        args.push(OsString::from("--noprogress"));
    }
    args.push(OsString::from("--"));
    args.push(OsString::from(check.archive));
    run_legacy(args)
}

fn run_unpack(unpack: cli::UnpackCli) -> Result<u8, Error> {
    let raw_output = profile_format_from_path(&unpack.archive).is_some_and(profile_format_is_raw);
    let destination = if unpack.here {
        PathBuf::from(".")
    } else if let Some(output) = unpack.output.clone() {
        output
    } else {
        inferred_unpack_output(&unpack.archive).ok_or_else(|| {
            Error::usage(
                "cannot infer an isolated destination for stdin; use `xc unpack - --here` or `--output DIR`",
            )
        })?
    };
    if destination != Path::new(".") && destination == unpack.archive {
        return Err(Error::usage(format!(
            "unpack destination '{}' is the archive; choose another --output DIR",
            destination.display()
        )));
    }
    if destination != Path::new(".") && is_non_empty(&destination)? {
        return Err(collision_error(
            &destination,
            format!(
                "xc unpack {} --output {}",
                unpack.archive.display(),
                suggested_collision_path(&destination).display()
            ),
        ));
    }
    if unpack.archive == Path::new("-") && !unpack.here && unpack.output.is_none() {
        return Err(Error::usage(
            "stdin has no neighboring archive name; use `xc unpack - --here` or `--output DIR`",
        ));
    }

    let mut args = vec![OsString::from("xc"), OsString::from("--extract")];
    if unpack.dry_run {
        args.push(OsString::from("--dry-run"));
    }
    if unpack.quiet {
        args.push(OsString::from("--quiet"));
    }
    if let Some(mode) = unpack.progress {
        args.push(OsString::from("--progress"));
        args.push(OsString::from(progress_mode_name(mode)));
    }
    if unpack.noprogress {
        args.push(OsString::from("--noprogress"));
    }
    if raw_output && !unpack.here {
        args.push(OsString::from("--raw-output-file"));
    }
    args.push(OsString::from("--"));
    args.push(OsString::from(unpack.archive));
    args.push(OsString::from(destination));
    run_legacy(args)
}

fn run_legacy(args: Vec<OsString>) -> Result<u8, Error> {
    let normalized = argv::normalize(args)?;
    let cli = cli::Cli::try_parse_from(&normalized).map_err(Error::Clap)?;
    let job = plan::Job::from_cli(cli, normalized)?;
    if job.dry_run {
        archive::dry_run(&job)?;
        if job.dry_run_json {
            job.write_json_plan(std::io::stderr())?;
        } else {
            job.write_plan(std::io::stderr())?;
        }
        return Ok(0);
    }
    if !job.quiet {
        for warning in &job.warnings {
            eprintln!("xc: warning: {warning}");
        }
    }
    // U4: the receipt is a result, not animation, so it survives a pipe; only
    // `-q` silences it. The plan line stays interactive, because it exists to
    // tell a waiting person what is about to happen.
    let interactive = !job.quiet && std::io::stderr().is_terminal();
    let started = (!job.quiet).then(Instant::now);
    if interactive {
        eprintln!("xc: {}", stats::job_preflight(&job));
    }
    let mut read_summary = archive::ReadSummary::default();
    let mut io_summary = None;
    let outcome = match job.mode {
        plan::Mode::Create => {
            let (outcome, _, io, _) = archive::create(&job)?;
            io_summary = io;
            outcome
        }
        plan::Mode::Extract => archive::extract_measured(&job, &mut read_summary)?,
        plan::Mode::Test => {
            let result = archive::test_archive_measured(&job, &mut read_summary);
            if job.dry_run_json {
                match &result {
                    Ok(_) => println!(
                        "{{\"schema_version\":\"xc.manifest.verify.v1\",\"status\":\"ok\",\"content_hash\":\"verified\",\"signature\":\"{}\"}}",
                        if job.manifest_public_key.is_some() || job.require_signature {
                            "verified"
                        } else {
                            "not_requested"
                        }
                    ),
                    Err(error) => println!(
                        "{{\"schema_version\":\"xc.manifest.verify.v1\",\"status\":\"failed\",\"content_hash\":\"failed_or_unavailable\",\"signature\":\"{}\",\"error\":{}}}",
                        if job.manifest_public_key.is_some() || job.require_signature {
                            "failed"
                        } else {
                            "not_requested"
                        },
                        serde_json::to_string(&error.to_string())
                            .unwrap_or_else(|_| "\"verification failed\"".to_string())
                    ),
                }
            }
            result?;
            archive::Outcome::Success
        }
        plan::Mode::List => unreachable!("canonical helper does not list archives"),
    };
    if let Some(started) = started {
        let receipt = stats::Receipt {
            input: io_summary,
            read: read_summary,
            skipped: match &outcome {
                archive::Outcome::Success => None,
                archive::Outcome::Partial { skipped } => Some(*skipped),
            },
        };
        eprintln!(
            "xc: {}",
            stats::job_receipt(&job, started.elapsed(), &receipt)
        );
    }
    map_outcome(outcome)
}

fn inferred_pack_output(sources: &[PathBuf], format: profile::Format) -> PathBuf {
    let name = if sources.len() == 1 {
        source_name(&sources[0])
    } else {
        std::env::current_dir()
            .ok()
            .and_then(|path| path.file_name().map(|name| name.to_os_string()))
            .unwrap_or_else(|| OsString::from("archive"))
    };
    PathBuf::from(format!("{}.{}", name.to_string_lossy(), format.as_str()))
}

fn profile_format_from_cli(format: cli::ArchiveFormat) -> profile::Format {
    match format {
        cli::ArchiveFormat::Tar => profile::Format::Tar,
        cli::ArchiveFormat::TarZstd => profile::Format::TarZstd,
        cli::ArchiveFormat::TarGzip => profile::Format::TarGzip,
        cli::ArchiveFormat::TarXz => profile::Format::TarXz,
        cli::ArchiveFormat::TarBzip2 => profile::Format::TarBzip2,
        cli::ArchiveFormat::TarLz4 => profile::Format::RawLz4,
        cli::ArchiveFormat::Zstd => profile::Format::RawZstd,
        cli::ArchiveFormat::Gzip => profile::Format::RawGzip,
        cli::ArchiveFormat::Bzip2 => profile::Format::RawBzip2,
        cli::ArchiveFormat::Lz4 => profile::Format::RawLz4,
        cli::ArchiveFormat::Xz => profile::Format::RawXz,
        cli::ArchiveFormat::SevenZ => profile::Format::SevenZ,
        cli::ArchiveFormat::Zip => profile::Format::Zip,
    }
}

/// The suffix table the `pack` surface uses.
///
/// This is the **third** in the codebase: `format::Format::from_path` and
/// `profile::Format::from_suffix` are the others, and a suffix has to be added
/// to all three or the two CLI surfaces disagree about what a destination
/// means. `.cbz` writing a zstd stream to a file called `.cbz` was exactly that
/// — the classic surface got it right and `pack` did not. Recorded as S26 in
/// SHIP-BACKLOG.md, beside S25's split of the same shape.
///
/// `.cbr` is deliberately absent: `profile::Format` has no RAR variant because
/// RAR cannot be written, and `plan::infer_container` refuses that destination
/// before a profile is ever resolved.
fn profile_format_from_path(path: &Path) -> Option<profile::Format> {
    let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
    [
        (".tar.zst", profile::Format::TarZstd),
        (".tar.gz", profile::Format::TarGzip),
        (".tar.xz", profile::Format::TarXz),
        (".tar.bz2", profile::Format::TarBzip2),
        (".tar.lz4", profile::Format::RawLz4),
        (".tar", profile::Format::Tar),
        (".7z", profile::Format::SevenZ),
        (".cb7", profile::Format::SevenZ),
        (".zip", profile::Format::Zip),
        (".cbz", profile::Format::Zip),
        (".zst", profile::Format::RawZstd),
        (".gz", profile::Format::RawGzip),
        (".xz", profile::Format::RawXz),
        (".bz2", profile::Format::RawBzip2),
        (".lz4", profile::Format::RawLz4),
    ]
    .into_iter()
    .find_map(|(suffix, format)| name.ends_with(suffix).then_some(format))
}

fn profile_format_flag(format: profile::Format) -> Result<&'static str, Error> {
    match format {
        profile::Format::TarZstd => Ok("--zstd"),
        profile::Format::TarGzip => Ok("--gzip"),
        profile::Format::TarXz => Ok("--xz"),
        profile::Format::TarBzip2 => Ok("--bzip2"),
        profile::Format::Tar => Ok("--tar"),
        profile::Format::Zip => Ok("--zip"),
        profile::Format::SevenZ => Ok("--7z"),
        profile::Format::RawZstd => Ok("--zstd"),
        profile::Format::RawGzip => Ok("--gzip"),
        profile::Format::RawXz => Ok("--xz"),
        profile::Format::RawBzip2 => Ok("--bzip2"),
        profile::Format::RawLz4 => Err(Error::usage(
            "lz4 is a read-only compatibility format; choose zstd, gzip, xz, or bzip2",
        )),
        profile::Format::Raw => Err(Error::usage(
            "raw output needs a compression format such as zstd, gzip, xz, or bzip2",
        )),
    }
}

fn profile_format_is_raw(format: profile::Format) -> bool {
    matches!(
        format,
        profile::Format::RawZstd
            | profile::Format::RawGzip
            | profile::Format::RawXz
            | profile::Format::RawBzip2
            | profile::Format::RawLz4
            | profile::Format::Raw
    )
}

fn print_profile_explanation(resolved: &profile::ResolvedProfile) {
    let explain = &resolved.explanation;
    eprintln!(
        "profile: {} — {}\nresolved: format {}, level {}, threads {}, metadata {}",
        explain.profile,
        explain.promise.goal,
        explain.format.as_str(),
        explain
            .level
            .map_or_else(|| "none".to_string(), |level| level.to_string()),
        explain.threads,
        match explain.metadata_policy {
            profile::MetadataPolicy::Normal => "normal",
            profile::MetadataPolicy::ConservativePortable => "conservative-portable",
        }
    );
    for decision in &explain.decisions {
        eprintln!(
            "  {}: {} ({})",
            decision.field, decision.value, decision.reason
        );
    }
}

fn source_name(source: &Path) -> OsString {
    source
        .file_name()
        .filter(|name| *name != std::ffi::OsStr::new(".") && *name != std::ffi::OsStr::new(".."))
        .map(OsString::from)
        .or_else(|| {
            std::env::current_dir()
                .ok()
                .and_then(|path| path.file_name().map(OsString::from))
        })
        .unwrap_or_else(|| OsString::from("archive"))
}

fn inferred_unpack_output(archive: &Path) -> Option<PathBuf> {
    if archive == Path::new("-") {
        return None;
    }
    let parent = archive.parent().unwrap_or_else(|| Path::new("."));
    let name = archive.file_name()?.to_string_lossy();
    let known_stem = [
        ".tar.zst", ".tar.gz", ".tar.bz2", ".tar.xz", ".tar.lz4", ".tar", ".7z", ".zip", ".zst",
        ".gz", ".bz2", ".xz",
    ]
    .iter()
    .find_map(|suffix| name.strip_suffix(suffix))
    .filter(|stem| !stem.is_empty());
    let stem = known_stem.unwrap_or_else(|| {
        Path::new(name.as_ref())
            .file_stem()
            .filter(|stem| !stem.is_empty())
            .and_then(|stem| stem.to_str())
            .unwrap_or(name.as_ref())
    });
    Some(parent.join(stem))
}

fn collision_error(path: &Path, command: String) -> Error {
    let suggestion = suggested_collision_path(path);
    Error::usage(format!(
        "destination '{}' already exists or is non-empty; choose an available name (for example '{}') or run `{}`",
        path.display(),
        suggestion.display(),
        command
    ))
}

fn suggested_collision_path(path: &Path) -> PathBuf {
    if path.is_dir() || path.extension().is_none() {
        return path.with_file_name(format!(
            "{}-2",
            path.file_name()
                .unwrap_or_else(|| std::ffi::OsStr::new("restore"))
                .to_string_lossy()
        ));
    }
    let name = path
        .file_name()
        .unwrap_or_else(|| std::ffi::OsStr::new("archive"));
    let name = name.to_string_lossy();
    let suffix = [
        ".tar.zst", ".tar.gz", ".tar.bz2", ".tar.xz", ".tar.lz4", ".tar", ".7z", ".zip", ".zst",
        ".gz", ".bz2", ".xz",
    ]
    .iter()
    .find(|suffix| name.ends_with(**suffix));
    match suffix {
        Some(suffix) => path.with_file_name(format!(
            "{}-2{}",
            name.strip_suffix(suffix).unwrap_or(name.as_ref()),
            suffix
        )),
        None => path.with_file_name(format!("{}-2", name)),
    }
}

fn is_non_empty(path: &Path) -> Result<bool, Error> {
    if !path.exists() {
        return Ok(false);
    }
    if !path.is_dir() {
        return Ok(true);
    }
    Ok(std::fs::read_dir(path)?.next().transpose()?.is_some())
}

fn format_sources(sources: &[PathBuf]) -> String {
    sources
        .iter()
        .map(|source| source.display().to_string())
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_examples_help(args: &[OsString]) -> bool {
    args.len() == 3 && args[1] == "help" && args[2] == "examples"
}

fn print_examples_help() {
    println!(
        "xc examples — safe archive jobs\n\
\n\
  Pack a folder:       xc pack photos/\n\
  See what is inside:  xc list photos.tar.zst\n\
  Check an archive:    xc check photos.tar.zst\n\
  Restore safely:      xc unpack photos.tar.zst\n\
  Restore one file:    xc -x --member photos/one.jpg photos.tar.zst restore\n\
  Send over SSH:       xc --format tar.zst photos - | ssh host 'xc -x --format tar.zst - /restore'\n\
\n\
`pack` chooses a destination and the balanced profile by default. `unpack`\n\
restores beside the archive into an isolated directory; use `--here` only when\n\
you explicitly want the current directory. Existing paths are kept by default\n\
and extraction is transactional unless `--in-place` is requested."
    );
}

fn map_outcome(outcome: archive::Outcome) -> Result<u8, Error> {
    match outcome {
        archive::Outcome::Success => Ok(0),
        archive::Outcome::Partial { skipped } => {
            eprintln!("xc: completed with {skipped} skipped entries");
            Ok(2)
        }
    }
}

fn clap_exit_code(e: &clap::Error) -> u8 {
    use clap::error::ErrorKind;
    match e.kind() {
        ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => 0,
        _ => 1,
    }
}

fn print_clap_guidance(error: &clap::Error) {
    use clap::error::ErrorKind;

    if matches!(
        error.kind(),
        ErrorKind::InvalidSubcommand | ErrorKind::UnknownArgument | ErrorKind::InvalidValue
    ) {
        eprintln!(
            "xc: start with a job: `xc pack SOURCE`, `xc unpack ARCHIVE`, or `xc help examples`"
        );
    }
}
