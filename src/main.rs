//! The `xc` command line.
//!
//! Everything below is a front end over the `xc` *library* crate: argv is
//! normalized, a [`xc::plan::Job`] is built, and the work itself happens in
//! [`xc::archive`]. See `src/lib.rs` for the library/binary split, and
//! `xc::engine` for the API a GUI links instead of spawning this binary.

use xc::{
    archive, argv, backup, bench, cli, error, format, interrupt, mistake, plan, profile, prompt,
    shell, source, stats,
};

use clap::Parser;
use error::Error;
use std::ffi::OsString;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

#[path = "../scripts/xc_docs.rs"]
#[allow(dead_code)]
mod xc_docs;

/// The single help source: the man page, completions, and `xc-help.txt` are
/// generated from this, and the job page below is rendered from it at
/// runtime, so the three cannot drift.
const HELP_SOURCE: &str = include_str!("../docs/help-source.toml");

fn main() -> ExitCode {
    // U17: bare `xc` takes clap's `arg_required_else_help` path — exit 2 on
    // stderr — so it is intercepted here, before `run` ever parses.
    if std::env::args_os().count() == 1 {
        print_job_page();
        return ExitCode::from(0);
    }
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(Error::Clap(e)) => {
            let code = clap_exit_code(&e);
            // U16: tar-only options name the migration page instead of
            // clap's stock `unexpected argument`.
            let raw: Vec<OsString> = std::env::args_os().collect();
            if let Some(message) = mistake::unimplemented_tar_option(&raw) {
                eprintln!("xc: {message}");
            } else {
                let _ = e.print();
                print_clap_guidance(&e);
            }
            ExitCode::from(code)
        }
        // A Ctrl-C that landed inside a commit comes back as an error, because
        // the transaction rolled itself back. "interrupted" alone is exactly
        // the silence U6 was written about, so report the state instead.
        Err(Error::Interrupted) => {
            // Not always `Cleaned`: the handler may already have decided this
            // was an abandoned commit, and hard-coding the clean answer here
            // was half of the pair of contradictory lines. `verdict` is what
            // the handler published before it let this thread see the flag.
            interrupt::report(interrupt::verdict());
            ExitCode::from(Error::Interrupted.exit_code() as u8)
        }
        Err(e) => {
            // U6: a member error that races the signal is the signal's
            // aftermath, not a second diagnosis. Keep `-q` to the one line.
            if archive::was_interrupted() {
                interrupt::report(interrupt::verdict());
                return ExitCode::from(Error::Interrupted.exit_code() as u8);
            }
            eprintln!("xc: {e}");
            ExitCode::from(e.exit_code() as u8)
        }
    }
}

fn run() -> Result<u8, Error> {
    let raw: Vec<_> = std::env::args_os().collect();
    let normalized = argv::normalize(raw)?;
    // U17: the top-level help is the job page, not the flag list.
    if is_top_level_help(&normalized) {
        print_job_page();
        return Ok(0);
    }
    if is_full_help(&normalized) {
        return print_full_help(&normalized);
    }
    if is_examples_help(&normalized) {
        print_examples_help();
        return Ok(0);
    }
    if let Some(job_help) = match_job_help(&normalized) {
        return print_job_help(&job_help);
    }
    // U16: a typo'd subcommand or a pasted tar cluster never reaches clap —
    // the first positional is checked before parsing, so `unpakc` suggests
    // `unpack` and `-czf` translates instead of erroring.
    if let Some(error) = mistake::check_first_arg(&normalized) {
        return Err(error);
    }
    let mut cli = cli::Cli::try_parse_from(&normalized).map_err(Error::Clap)?;
    if let Some(cmd) = cli.command.take() {
        match cmd {
            cli::Command::Pack(pack) => return run_pack(pack),
            cli::Command::Unpack(unpack) => return run_unpack(unpack),
            cli::Command::Cat(cat) => return run_cat(cat),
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
                    list.long,
                    list.tree,
                    list.depth,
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
        // U9: a dry run says where the restore would land, with the same
        // plan line the real run prints first. U19: a pack dry run prints
        // its preflight the same way (classic packs carry no profile or
        // derived-name clause, so that line reads as before).
        if matches!(
            job.kind,
            plan::Kind::Extract { .. } | plan::Kind::Create { .. }
        ) {
            eprintln!("xc: {}", stats::job_preflight(&job));
        }
        // U14: a dry run previews the top level, the junk, and the
        // conflicts on a terminal; piped output stays the stable plan.
        let preview = if matches!(job.kind, plan::Kind::Extract { .. }) {
            Some(archive::preview_extract(&job)?)
        } else {
            None
        };
        if let Some(preview) = &preview
            && std::io::stderr().is_terminal()
        {
            eprint!("{}", archive::render_preview_block(preview, &job));
        }
        if job.dry_run_json {
            job.write_json_plan(std::io::stderr(), preview.as_ref())?;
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
    // U6: what a Ctrl-C would be interrupting, declared before it can happen,
    // and the handler armed here rather than wherever staging happens to be
    // created — `--in-place` creates none.
    if let Some(activity) = interrupt_activity(&job) {
        interrupt::register(activity);
        archive::install_interrupt_handler();
    }
    // U4: the receipt is a result, not animation, so it survives a pipe; only
    // `-q` silences it. The plan line stays interactive, because it exists to
    // tell a waiting person what is about to happen.
    let interactive = !job.quiet && std::io::stderr().is_terminal();
    let started = (!job.quiet).then(Instant::now);
    if interactive {
        eprintln!("xc: {}", stats::job_preflight(&job));
    }
    // U14: the same preview block the dry run shows, but only when there
    // is something worth saying before the write — a multi-top archive or
    // a conflict under the current policy. A clean single top restores
    // without the extra listing pass. Never waits for input (U10 owns the
    // only prompt).
    if interactive && matches!(job.mode, plan::Mode::Extract) && !job.dry_run {
        let preview = archive::preview_extract(&job)?;
        if preview.show_in_preflight() {
            eprint!("{}", archive::render_preview_block(&preview, &job));
        }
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
        if let Some(summary) = io_summary {
            // Archive bytes for create is the dest file size; for other modes
            // we skip B2 io line (B2 throughput is defined for create).
            if let plan::Kind::Create { dest, .. } = &job.kind
                && let Ok(meta) = std::fs::metadata(dest)
            {
                let archive_bytes = meta.len();
                let io = stats::IoInfo::new(
                    summary.logical_bytes,
                    archive_bytes,
                    st.wall,
                    summary.counts,
                );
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

/// What an interrupt would be cutting short. `list` and `check` write nothing,
/// so there is no state to describe and nothing to register.
fn interrupt_activity(job: &plan::Job) -> Option<interrupt::Activity> {
    match &job.kind {
        plan::Kind::Create { dest, .. } => Some(interrupt::Activity::Pack {
            dest: dest.clone(),
            remove_sources: job.remove,
        }),
        plan::Kind::Extract { dest_dir, .. } => Some(interrupt::Activity::Unpack {
            dest: named_destination(dest_dir, job),
            in_place: job.in_place,
        }),
        plan::Kind::List { .. } | plan::Kind::Test { .. } => None,
    }
}

/// The destination as something worth printing. `-C dir` leaves the extract
/// destination as `.`, and "`.` is incomplete" tells the reader nothing; every
/// other spelling is already the name the user typed, and stays that way.
fn named_destination(dest_dir: &Path, job: &plan::Job) -> PathBuf {
    if dest_dir != Path::new(".") && dest_dir != Path::new("") {
        return dest_dir.to_path_buf();
    }
    job.directory
        .clone()
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_else(|| dest_dir.to_path_buf())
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

/// Whether a `--only` value reads as an include glob rather than an exact
/// member name (U11). Keep in sync with the `--only` help text.
fn has_glob_meta(value: &str) -> bool {
    value.contains(['*', '?', '[', '{'])
}

fn run_cat(cat: cli::CatCli) -> Result<u8, Error> {
    if cat.members.len() != 1 {
        return Err(Error::usage(format!(
            "xc cat reads one file member; restore several members or a directory with `xc unpack {} --only PATH...`",
            shell::quote(&cat.archive),
        )));
    }
    archive::cat(&cat.archive, &cat.members[0]).map(|_| 0)
}

fn run_pack(pack: cli::PackCli) -> Result<u8, Error> {
    let mut sources = pack.sources;
    // U18: `--files-from` sources join the positional ones before any of the
    // shape checks below, so missing-file, archive-lookalike, raw-arity, and
    // collision errors all see the full source list. `--verbatim-files-from`
    // without `--files-from` and mixing it with NUL records are usage errors,
    // the same rules the classic surface enforces.
    if pack.verbatim_files_from && pack.files_from.is_empty() {
        return Err(Error::usage(
            "--verbatim-files-from requires --files-from FILE",
        ));
    }
    for file in &pack.files_from {
        sources.extend(source::read_file_list(
            file,
            pack.null,
            pack.verbatim_files_from,
        )?);
    }
    if sources.is_empty() {
        return Err(Error::usage(
            "create requires at least one source from SOURCE... or --files-from",
        ));
    }
    // U18: `-C` resolves before everything else, so existence checks,
    // collision detection, and the archive itself all see post-chdir paths —
    // matching the classic surface's path model, where a relative
    // destination resolves inside `-C` as well.
    let directory = pack.directory.clone();
    if let Some(directory) = &directory {
        std::env::set_current_dir(directory).map_err(|error| Error::io_path(directory, error))?;
    }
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
    let mut output = requested_output
        .clone()
        .unwrap_or_else(|| inferred_pack_output(&sources, resolved.format()));
    let missing_sources: Vec<_> = sources
        .iter()
        .filter(|source| source.as_path() != Path::new("-") && !source.exists())
        .collect();
    if !missing_sources.is_empty() {
        let missing: Vec<&Path> = missing_sources.iter().map(|s| s.as_path()).collect();
        return Err(Error::usage(format!(
            "source path{} {} not found; correct the path, or use `xc unpack ARCHIVE` when you meant to restore\n  pack: `xc pack {} --output {}`{}",
            if missing_sources.len() == 1 { "" } else { "s" },
            missing
                .iter()
                .map(|source| shell::quote(source))
                .collect::<Vec<_>>()
                .join(", "),
            format_sources(&sources),
            shell::quote(&output),
            shell::unpastable_note(
                &missing
                    .iter()
                    .chain(std::iter::once(&output.as_path()))
                    .copied()
                    .collect::<Vec<_>>()
            ),
        )));
    }
    if sources.len() == 1
        && format::Format::looks_like_archive(&sources[0])
        && !format::Format::looks_like_archive(&output)
    {
        let mut forced = output.as_os_str().to_os_string();
        forced.push(".tar.zst");
        let forced = PathBuf::from(forced);
        return Err(Error::usage(format!(
            "{} looks like an archive and {} does not; this may be a reversed restore\n  unpack: `xc unpack {} --output {}`\n  pack anyway: `xc pack {} --output {}`{}",
            shell::quote(&sources[0]),
            shell::quote(&output),
            shell::quote(&sources[0]),
            shell::quote(&output),
            shell::quote(&sources[0]),
            shell::quote(&forced),
            shell::unpastable_note(&[sources[0].as_path(), output.as_path()]),
        )));
    }
    if profile_format_is_raw(resolved.format()) && sources.len() != 1 {
        return Err(Error::usage(
            "raw compression packs exactly one file; choose a tar.* format to pack multiple sources",
        ));
    }
    // U19: a derived name over more than one source comes from the current
    // directory — the one most likely to be wrong — so on a TTY the run
    // asks before writing. `n` exits 1 with the targeted message naming
    // `--output`; non-TTY proceeds as today. Single-source derived names
    // come from the source itself and need no confirmation.
    if requested_output.is_none()
        && sources.len() > 1
        && prompt::can_prompt(pack.quiet, pack.dry_run)
        && !prompt::confirm(&format!("write {}? [Y/n]", shell::quote(&output),))
    {
        return Err(Error::usage(format!(
            "not writing {}; pass `--output PATH` to choose the destination",
            shell::quote(&output),
        )));
    }
    if pack.explain {
        print_profile_explanation(&resolved);
        // U12: the junk filter is a named source policy, so --explain names
        // it alongside the profile resolution (A17: nothing skipped
        // invisibly).
        if pack.include_junk {
            eprintln!("junk:      kept (--include-junk)");
        } else {
            eprintln!(
                "junk:      excluded OS-junk (.DS_Store, ._* AppleDouble, __MACOSX/, Thumbs.db, desktop.ini, .Spotlight-V100, .Trashes; --include-junk keeps)"
            );
        }
    }
    if requested_output.is_none() && output.exists() {
        let extra: Vec<&Path> = sources.iter().map(PathBuf::as_path).collect();
        // U15: the suggested command must be a fix, not the same collision
        // retyped. `--output` names the *free* path, as `unpack`'s collision
        // has always done; naming the taken one produced a paste that failed
        // with the identical error.
        let existing = collision_error(
            &output,
            format!(
                "xc pack {} --output {}",
                format_sources(&sources),
                shell::quote(&suggested_collision_path(&output))
            ),
            &extra,
        );
        // U10: the same offer for a derived pack destination. `--force`
        // is never offered by the prompt — it does not apply to derived
        // names anyway — and off a terminal, under `-q`, or for a dry run
        // the error stands.
        if prompt::can_prompt(pack.quiet, pack.dry_run) {
            let free = suggested_collision_path(&output);
            if prompt::confirm(&format!(
                "{} exists — write {} instead? [Y/n]",
                shell::quote(&output),
                shell::quote(&free)
            )) {
                if free.exists() {
                    // The offered name was taken between the offer and the
                    // answer. Report the name the user actually approved,
                    // not the one they already declined.
                    return Err(collision_error(
                        &free,
                        format!(
                            "xc pack {} --output {}",
                            format_sources(&sources),
                            shell::quote(&suggested_collision_path(&free))
                        ),
                        &extra,
                    ));
                }
                output = free;
            } else {
                return Err(existing);
            }
        } else {
            return Err(existing);
        }
    }
    if sources.iter().any(|source| source == &output) {
        return Err(Error::usage(format!(
            "pack output {} is also a source; choose another --output PATH",
            shell::quote(&output)
        )));
    }

    let mut args = vec![OsString::from("xc"), OsString::from("--create")];
    args.push(OsString::from(profile_format_flag(resolved.format())?));
    // U19: the profile word and the derived-name bit ride the round trip the
    // way `--progress` does, so the plan line can name both. `requested_output
    // == None` means xc derived the name — from the lone source, or from the
    // current directory for multi-source packs.
    args.push(OsString::from("--pack-profile"));
    args.push(OsString::from(profile.as_str()));
    if requested_output.is_none() {
        args.push(OsString::from("--pack-derived"));
    }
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
    if pack.include_junk {
        args.push(OsString::from("--include-junk"));
    }
    for _ in 0..pack.verbose {
        args.push(OsString::from("--verbose"));
    }
    for exclude in pack.exclude {
        args.extend([OsString::from("--exclude"), OsString::from(exclude)]);
    }
    // U18: the round trip carries every create-side source control, so the
    // classic implementation (including `--remove`'s preflight) runs
    // unchanged. `run_pack` already chdir'd into `-C` and anchored the
    // destination to the caller's directory, so the classic job must not
    // chdir again — a relative `-C` would resolve against the wrong
    // directory.
    for exclude_from in &pack.exclude_from {
        args.extend([
            OsString::from("--exclude-from"),
            OsString::from(exclude_from),
        ]);
    }
    if let Some(stats) = &pack.stats {
        // U18: classic `--stats` is `require_equals`, so the mode must ride
        // in the same token. Pushed as two, the mode parsed as a positional
        // source and `--stats=phases` died with "phases: No such file".
        if stats.is_empty() {
            args.push(OsString::from("--stats"));
        } else {
            args.push(OsString::from(format!("--stats={stats}")));
        }
    }
    if pack.remove {
        args.push(OsString::from("--remove"));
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
    // U9: the smart rule applies only when xc chose the name. An explicit
    // `--output` or `--here` is literal, exactly as before.
    let (mut destination, rule, smart_strip) = if unpack.here {
        (PathBuf::from("."), cli::DestinationRule::Explicit, 0)
    } else if let Some(output) = unpack.output.clone() {
        (output, cli::DestinationRule::Explicit, 0)
    } else if unpack.archive == Path::new("-") {
        return Err(Error::usage(
            "stdin has no neighboring archive name; use `xc unpack - --here` or `--output DIR`",
        ));
    } else {
        match archive::single_top_dir(&unpack.archive)? {
            // The aunpack rule: the archive's one top-level folder becomes
            // the destination, and its leading components are stripped on
            // the way in so `photos/` comes back as `photos/`. The scan
            // decides the strip count: uniformly `./`-prefixed archives
            // need two, bare ones need one.
            Some(smart) => (
                unpack
                    .archive
                    .parent()
                    .unwrap_or_else(|| Path::new("."))
                    .join(&smart.top),
                cli::DestinationRule::SingleTopDir,
                smart.strip,
            ),
            None => (
                inferred_unpack_output(&unpack.archive).ok_or_else(|| {
                    Error::usage(
                        "cannot infer an isolated destination for stdin; use `xc unpack - --here` or `--output DIR`",
                    )
                })?,
                cli::DestinationRule::Isolated,
                0,
            ),
        }
    };
    // U18: a user strip and the smart strip are two answers to the same
    // question, so combining them is refused rather than resolved by
    // precedence. (`--here` and `--output` never take the smart path, so a
    // strip there is always the user's own.)
    if rule == cli::DestinationRule::SingleTopDir && unpack.strip_components > 0 {
        return Err(Error::usage(
            "the archive's single top-level folder already sets the strip; use --output DIR with --strip-components N to control it yourself",
        ));
    }
    if destination != Path::new(".") && destination == unpack.archive {
        return Err(Error::usage(format!(
            "unpack destination {} is the archive; choose another --output DIR",
            shell::quote(&destination)
        )));
    }
    // U18: an explicit conflict policy opts into resolving per-member
    // conflicts, so a non-empty `--output` is the job, not a collision —
    // exactly as the classic surface treats it. Without one, the U10
    // collision error (and its TTY prompt for derived destinations) stands.
    let overwriting = unpack.keep_existing
        || unpack.overwrite
        || unpack.overwrite_if_newer
        || unpack.fail_on_conflict;
    let collision = destination != Path::new(".")
        && !(unpack.output.is_some() && overwriting)
        && is_non_empty(&destination)?;
    if collision {
        let existing = collision_error(
            &destination,
            format!(
                "xc unpack {} --output {}",
                shell::quote(&unpack.archive),
                shell::quote(&suggested_collision_path(&destination))
            ),
            &[&unpack.archive],
        );
        // U10: on a TTY, offer the free name — but only when xc chose it.
        // An explicit `--output` is literal, so the message stands, and
        // `--force` is never offered, only named by the error text as today.
        // Off a terminal, under `-q`, or for a dry run, the error stands so
        // scripts cannot be surprised.
        if unpack.output.is_none() && prompt::can_prompt(unpack.quiet, unpack.dry_run) {
            let free = suggested_collision_path(&destination);
            // Directory destinations read with a trailing slash, as in
            // `photos/ already exists — restore to photos-2/ instead?`.
            // The free name takes the taken one's mark: it will hold the
            // same kind of content.
            let mark = if destination.is_dir() { "/" } else { "" };
            if prompt::confirm(&format!(
                "{}{} already exists — restore to {}{} instead? [Y/n]",
                shell::quote(&destination),
                mark,
                shell::quote(&free),
                mark,
            )) && !is_non_empty(&free)?
                && free != unpack.archive
            {
                destination = free;
            } else {
                return Err(existing);
            }
        } else {
            return Err(existing);
        }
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
    // U11: --only takes exact names and include globs alike. Values with
    // glob metacharacters ride the existing --include machinery; the rest
    // ride --member, which keeps A13's missing-member error before any
    // write. A literal `*` in a real member name stays reachable through
    // the classic --member spelling.
    let mut only_globs = false;
    for only in &unpack.only {
        if has_glob_meta(only) {
            only_globs = true;
            args.extend([OsString::from("--include"), OsString::from(only)]);
        } else {
            args.extend([OsString::from("--member"), OsString::from(only)]);
        }
    }
    // U11: `--only` is a positive selection, so a glob that matches nothing
    // is a mistake. Without this, `--only 'photos/a[1].txt'` restored
    // nothing and exited 0 — A13's missing-member promise held for exact
    // names only. Classic `--include` keeps its filter semantics.
    if only_globs {
        args.push(OsString::from("--require-match"));
    }
    if unpack.json {
        args.push(OsString::from("--json"));
    }
    if unpack.no_junk {
        args.push(OsString::from("--no-junk"));
    }
    // U9: the rule travels the classic round trip the way `--progress`
    // does, so the plan line, receipts, and dry-run documents can name it.
    // The strip is what makes the top folder land as itself rather than
    // nested under a copy of its own name. U18: a user `--strip-components`
    // rides the same flag only for non-smart destinations, where it cannot
    // collide with the smart strip — combining both is refused above.
    args.push(OsString::from("--destination-rule"));
    args.push(OsString::from(rule.as_str()));
    if rule == cli::DestinationRule::SingleTopDir {
        args.push(OsString::from("--strip-components"));
        args.push(OsString::from(smart_strip.to_string()));
    } else if unpack.strip_components > 0 {
        args.push(OsString::from("--strip-components"));
        args.push(OsString::from(unpack.strip_components.to_string()));
    }
    // U18: the extract-side conflict policy, staging mode, and metadata
    // policy ride the classic flags unchanged, so both surfaces share the one
    // implementation in `plan::Job::from_cli`.
    if unpack.keep_existing {
        args.push(OsString::from("--keep-existing"));
    }
    if unpack.overwrite {
        args.push(OsString::from("--overwrite"));
    }
    if unpack.overwrite_if_newer {
        args.push(OsString::from("--overwrite-if-newer"));
    }
    if unpack.fail_on_conflict {
        args.push(OsString::from("--fail-on-conflict"));
    }
    if unpack.in_place {
        args.push(OsString::from("--in-place"));
    }
    for preserve in &unpack.preserve {
        args.extend([OsString::from("--preserve"), OsString::from(preserve)]);
    }
    for no_preserve in &unpack.no_preserve {
        args.extend([OsString::from("--no-preserve"), OsString::from(no_preserve)]);
    }
    if unpack.strict_metadata {
        args.push(OsString::from("--strict-metadata"));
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
        // U9: a dry run says where the restore would land, with the same
        // plan line the real run prints first. U19: a pack dry run prints
        // its preflight the same way (classic packs carry no profile or
        // derived-name clause, so that line reads as before).
        if matches!(
            job.kind,
            plan::Kind::Extract { .. } | plan::Kind::Create { .. }
        ) {
            eprintln!("xc: {}", stats::job_preflight(&job));
        }
        // U14: a dry run previews the top level, the junk, and the
        // conflicts on a terminal; piped output stays the stable plan.
        let preview = if matches!(job.kind, plan::Kind::Extract { .. }) {
            Some(archive::preview_extract(&job)?)
        } else {
            None
        };
        if let Some(preview) = &preview
            && std::io::stderr().is_terminal()
        {
            eprint!("{}", archive::render_preview_block(preview, &job));
        }
        if job.dry_run_json {
            job.write_json_plan(std::io::stderr(), preview.as_ref())?;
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
    // U6: what a Ctrl-C would be interrupting, declared before it can happen,
    // and the handler armed here rather than wherever staging happens to be
    // created — `--in-place` creates none.
    if let Some(activity) = interrupt_activity(&job) {
        interrupt::register(activity);
        archive::install_interrupt_handler();
    }
    // U4: the receipt is a result, not animation, so it survives a pipe; only
    // `-q` silences it. The plan line stays interactive, because it exists to
    // tell a waiting person what is about to happen.
    let interactive = !job.quiet && std::io::stderr().is_terminal();
    let started = (!job.quiet).then(Instant::now);
    if interactive {
        eprintln!("xc: {}", stats::job_preflight(&job));
    }
    // U14: the same preview block the dry run shows, but only when there
    // is something worth saying before the write — a multi-top archive or
    // a conflict under the current policy. A clean single top restores
    // without the extra listing pass. Never waits for input (U10 owns the
    // only prompt).
    if interactive && matches!(job.mode, plan::Mode::Extract) && !job.dry_run {
        let preview = archive::preview_extract(&job)?;
        if preview.show_in_preflight() {
            eprint!("{}", archive::render_preview_block(&preview, &job));
        }
    }
    let mut read_summary = archive::ReadSummary::default();
    let mut io_summary = None;
    let mut phases = None;
    let snap = job.stats.is_some().then(stats::Snapshot::capture);
    let outcome = match job.mode {
        plan::Mode::Create => {
            // U18/A10: `--stats=phases` reaches this path too, so the phase
            // breakdown has to be kept rather than dropped — the job
            // surface re-enters here, and it printed the summary block
            // without the phases the mode asked for.
            let (outcome, measured, io, _) = archive::create(&job)?;
            phases = measured;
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
    if let Some(snap) = snap {
        let st = snap.elapsed();
        stats::print_stats(&st);
        if let Some(summary) = io_summary
            && let plan::Kind::Create { dest, .. } = &job.kind
            && let Ok(meta) = std::fs::metadata(dest)
        {
            let archive_bytes = meta.len();
            let io = stats::IoInfo::new(
                summary.logical_bytes,
                archive_bytes,
                st.wall,
                summary.counts,
            );
            stats::print_io_stats(&io);
        }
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

fn collision_error(path: &Path, command: String, extra: &[&Path]) -> Error {
    let suggestion = suggested_collision_path(path);
    // U15: the suggestion must paste. The quoted paths carry the escaping;
    // the note covers every named path — destination, suggestion, and the
    // command's own — when one cannot be spelled by any shell word.
    let mut named: Vec<&Path> = vec![path, &suggestion];
    named.extend(extra.iter().copied());
    Error::usage(format!(
        "destination {} already exists or is non-empty; choose an available name (for example {}) or run `{}`{}",
        shell::quote(path),
        shell::quote(&suggestion),
        command,
        shell::unpastable_note(&named),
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

/// Sources for embedding in a suggested command: each quoted on its own
/// (U15), so `my photos/` pastes back as one source, not two.
fn format_sources(sources: &[PathBuf]) -> String {
    sources
        .iter()
        .map(|source| shell::quote(source))
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_examples_help(args: &[OsString]) -> bool {
    args.len() == 3 && args[1] == "help" && args[2] == "examples"
}

/// U17: bare `xc` is intercepted in `main` (clap would exit 2 on stderr).
/// These are the remaining top-level help spellings that print the job page
/// instead of the flag list.
fn is_top_level_help(args: &[OsString]) -> bool {
    match args.len() {
        2 => args[1] == "--help" || args[1] == "-h" || args[1] == "help",
        _ => false,
    }
}

/// U17: `xc help --all` prints today's full page.
fn is_full_help(args: &[OsString]) -> bool {
    args.len() == 3 && args[1] == "help" && args[2] == "--all"
}

/// U17: `xc help <job>` prints one command's help. Jobs only — `help backup`
/// resolves to the same page as `backup --help`.
fn match_job_help(args: &[OsString]) -> Option<Vec<OsString>> {
    if args.len() != 3 || args[1] != "help" {
        return None;
    }
    let job = args[2].to_str()?;
    // Keep in sync with `cli::Command`: every subcommand is helpable.
    const JOBS: &[&str] = &[
        "pack", "unpack", "check", "cat", "bench", "info", "list", "backup", "restore",
    ];
    if !JOBS.contains(&job) {
        return None;
    }
    // The real argv[0], not a literal: on Windows it is `xc.exe`, and clap
    // prints it in the usage line, so `xc help pack` and `xc pack --help`
    // would otherwise disagree.
    Some(vec![
        args[0].clone(),
        OsString::from(job),
        OsString::from("--help"),
    ])
}

/// U17: the job page is `xc-help.txt` rendered from the same source as the
/// generated artifacts, so the man page, completions, and this page agree.
fn print_job_page() {
    match xc_docs::render(HELP_SOURCE) {
        Ok(artifacts) => {
            if let Some(page) = artifacts.iter().find(|a| a.path == "xc-help.txt") {
                print!("{0}", page.contents);
                return;
            }
            eprintln!("xc: job help is unavailable");
            std::process::exit(1);
        }
        Err(error) => {
            eprintln!("xc: job help is unavailable: {error}");
            std::process::exit(1);
        }
    }
}

/// U17: the full page is clap's own long help, which is what `xc --help`
/// printed before this story.
fn print_full_help(args: &[OsString]) -> Result<u8, Error> {
    let mut full: Vec<OsString> = vec![args[0].clone(), OsString::from("--help")];
    if args.len() > 3 {
        full.extend(args[3..].iter().cloned());
    }
    cli::Cli::try_parse_from(&full)
        .map(|_| 0)
        .map_err(Error::Clap)
}

/// U17: one command's help, rendered by clap exactly as `<job> --help` does.
fn print_job_help(argv: &[OsString]) -> Result<u8, Error> {
    cli::Cli::try_parse_from(argv)
        .map(|_| 0)
        .map_err(Error::Clap)
}

fn print_examples_help() {
    println!(
        "xc examples — safe archive jobs\n\
\n\
  Pack a folder:       xc pack photos/\n\
  See what is inside:  xc list photos.tar.zst\n\
  Check an archive:    xc check photos.tar.zst\n\
  Restore safely:      xc unpack photos.tar.zst\n\
  Restore some files:  xc unpack photos.tar.zst --only 'photos/*.yml'\n\
  Read one file:       xc cat photos.tar.zst photos/one.jpg\n\
  Restore one file:    xc -x --member photos/one.jpg photos.tar.zst restore\n\
  Send over SSH:       xc --format tar.zst photos - | ssh host 'xc -x --format tar.zst - /restore'\n\
\n\
`pack` chooses a destination and the balanced profile by default. `unpack`\n\
restores a lone top-level folder as itself, and otherwise uses an isolated\n\
directory beside the archive; use `--here` only when\n\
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
