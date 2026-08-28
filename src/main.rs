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
