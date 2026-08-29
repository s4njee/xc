mod archive;
mod argv;
mod bench;
mod cli;
mod codec;
mod corpus;
mod environment;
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
    // B4: per-phase breakdown is returned from archive::create when
    // `job.stats == Some("phases")`; overhead is Instant only and <1% on
    // many-small when flag absent.
    let snap = job.stats.is_some().then(stats::Snapshot::capture);
    let (outcome, phases, io_summary, _output) = match job.mode {
        plan::Mode::Create => {
            let (o, p, io, ab) = archive::create(&job)?;
            (o, p, io, ab)
        }
        plan::Mode::Extract => (archive::extract(&job)?, None, None, Default::default()),
        plan::Mode::List => (archive::list(&job)?, None, None, Default::default()),
        plan::Mode::Test => (archive::test_archive(&job)?, None, None, Default::default()),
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
