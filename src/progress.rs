//! Progress bars on stderr when it is a TTY and neither `--quiet` nor `-v`.

use crate::plan::Job;
use indicatif::{ProgressBar, ProgressStyle};
use std::fmt::Display;
use std::io::{self, IsTerminal, Write};
use std::time::Duration;

pub struct Progress {
    bar: Option<ProgressBar>,
}

impl Progress {
    pub fn entries(job: &Job, n: u64) -> Self {
        Self::bar(
            job.quiet,
            job.verbosity(),
            n,
            "{bar:30.cyan/blue} {pos}/{len} entries",
        )
    }

    pub fn bytes(job: &Job, n: u64) -> Self {
        Self::bar(
            job.quiet,
            job.verbosity(),
            n,
            "{bar:30.cyan/blue} {bytes}/{total_bytes} {bytes_per_sec}",
        )
    }

    pub fn spinner(job: &Job) -> Self {
        Self::spinner_flags(job.quiet, job.verbosity())
    }

    pub fn spinner_flags(quiet: bool, verbose: u8) -> Self {
        if !enabled(quiet, verbose) {
            return Self { bar: None };
        }
        let bar = ProgressBar::new_spinner();
        let style = ProgressStyle::with_template("{spinner:.green} {pos} {wide_msg}")
            .unwrap_or_else(|_| ProgressStyle::default_spinner());
        bar.set_style(style);
        bar.enable_steady_tick(Duration::from_millis(80));
        Self { bar: Some(bar) }
    }

    fn bar(quiet: bool, verbose: u8, n: u64, template: &str) -> Self {
        if !enabled(quiet, verbose) {
            return Self { bar: None };
        }
        let bar = ProgressBar::new(n);
        let style = ProgressStyle::with_template(template)
            .unwrap_or_else(|_| ProgressStyle::default_bar())
            .progress_chars("=>-");
        bar.set_style(style);
        Self { bar: Some(bar) }
    }

    pub fn inc(&self, n: u64) {
        if let Some(bar) = &self.bar {
            bar.inc(n);
        }
    }

    pub fn set_message(&self, msg: impl Display) {
        if let Some(bar) = &self.bar {
            bar.set_message(msg.to_string());
        }
    }
}

impl Drop for Progress {
    fn drop(&mut self) {
        if let Some(bar) = self.bar.take() {
            bar.finish_and_clear();
        }
    }
}

fn enabled(quiet: bool, verbose: u8) -> bool {
    !quiet && verbose == 0 && io::stderr().is_terminal()
}

/// Per-entry log on stderr. `-v` is the name; `-vv` adds the size.
pub fn log_entry(job: &Job, name: impl Display, size: Option<u64>) {
    if job.verbosity() == 0 {
        return;
    }
    let _ = if job.verbosity() >= 2 {
        match size {
            Some(n) => writeln!(io::stderr(), "{n}\t{name}"),
            None => writeln!(io::stderr(), "{name}"),
        }
    } else {
        writeln!(io::stderr(), "{name}")
    };
}
