mod archive;
mod argv;
mod bench;
mod cli;
mod codec;
mod error;
mod format;
mod plan;
mod progress;
mod source;
mod stats;

use clap::Parser;
use error::Error;
use std::process::ExitCode;

fn main() -> ExitCode {
    match run() {
        Ok(code) => ExitCode::from(code),
        Err(Error::Clap(e)) => {
            let code = clap_exit_code(&e);
            let _ = e.print();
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
    let mut cli = cli::Cli::try_parse_from(&normalized).map_err(Error::Clap)?;
    if let Some(cmd) = cli.command.take() {
        match cmd {
            cli::Command::Bench(b) => return bench::run(b, normalized),
        }
    }
    let job = plan::Job::from_cli(cli, normalized)?;
    if job.dry_run {
        job.write_plan(std::io::stderr())?;
        return Ok(0);
    }
    if !job.quiet {
        for w in &job.warnings {
            eprintln!("xc: warning: {w}");
        }
    }
    // Stats: wall (monotonic Instant) + getrusage(RUSAGE_SELF) for threads.
    // Zero-cost when flag absent: only capture if requested.
    // B2: for create, also gather logical input bytes (sum of file sizes),
    // archive bytes, ratio (3 s.f.), throughput, entries split.
    let pre_io = if job.stats.is_some() {
        match &job.kind {
            plan::Kind::Create { sources, .. } => {
                // Honor -C for the walk so stats match what is actually archived.
                // Do this before snapshot so walk time is not counted in wall.
                if let Some(dir) = &job.directory {
                    let _ = std::env::set_current_dir(dir);
                }
                match crate::source::walk(
                    sources,
                    &crate::source::WalkOptions {
                        dereference: job.dereference,
                        exclude: &job.exclude,
                        exclude_from: &job.exclude_from,
                    },
                ) {
                    Ok(walked) => {
                        let (logical, counts) = crate::source::summarize_walked(&walked);
                        Some((logical, counts))
                    }
                    Err(_) => None,
                }
            }
            _ => None,
        }
    } else {
        None
    };
    let snap = job.stats.is_some().then(stats::Snapshot::capture);
    let outcome = match job.mode {
        plan::Mode::Create => archive::create(&job)?,
        plan::Mode::Extract => archive::extract(&job)?,
        plan::Mode::List => archive::list(&job)?,
        plan::Mode::Test => archive::test_archive(&job)?,
    };
    if let Some(s) = snap {
        let st = s.elapsed();
        stats::print_stats(&st);
        if let Some((logical, counts)) = pre_io {
            // Archive bytes for create is the dest file size; for other modes
            // we skip B2 io line (B2 throughput is defined for create).
            if let plan::Kind::Create { dest, .. } = &job.kind {
                if let Ok(meta) = std::fs::metadata(dest) {
                    let archive_bytes = meta.len();
                    let io = stats::IoInfo::new(logical, archive_bytes, st.wall, counts);
                    stats::print_io_stats(&io);
                }
            }
        }
    }
    map_outcome(outcome)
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
