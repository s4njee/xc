//! One-line, phase-aware progress on stderr for interactive commands.

use crate::plan::Job;
use indicatif::{HumanBytes, ProgressBar, ProgressStyle};
use std::fmt::Display;
use std::io::{self, IsTerminal, Read, Seek, SeekFrom, Write};
use std::sync::{Arc, Mutex};
use std::time::Duration;

pub struct Progress {
    bar: Option<ProgressBar>,
    state: Arc<Mutex<CompressionState>>,
}

#[derive(Default)]
struct CompressionState {
    uncompressed: u64,
    compressed: u64,
    current: String,
}

impl Progress {
    /// An indeterminate stream display. Unlike a percentage bar it does not
    /// need to traverse every source before writing the first archive member.
    pub fn compression(job: &Job) -> Self {
        let state = Arc::new(Mutex::new(CompressionState::default()));
        if !enabled(job.quiet) {
            return Self { bar: None, state };
        }
        let bar = ProgressBar::new_spinner();
        let template = if colors_enabled() {
            "{spinner:.green} {prefix:>12} {wide_msg} | {elapsed_precise}"
        } else {
            "{spinner} {prefix:>12} {wide_msg} | {elapsed_precise}"
        };
        bar.set_style(
            ProgressStyle::with_template(template)
                .unwrap_or_else(|_| ProgressStyle::default_spinner()),
        );
        bar.set_prefix("Compressing");
        bar.enable_steady_tick(Duration::from_millis(80));
        let progress = Self {
            bar: Some(bar),
            state,
        };
        progress.refresh();
        progress
    }

    pub fn spinner(job: &Job) -> Self {
        Self::spinner_flags(job.quiet, job.verbosity())
    }

    pub fn spinner_flags(quiet: bool, verbose: u8) -> Self {
        // Extraction's existing verbose paths write directly to stderr. Keep
        // its spinner disabled in that mode; compression uses `bar.println`
        // and can safely keep the byte bar live under `--verbose`.
        if !enabled(quiet) || verbose > 0 {
            return Self {
                bar: None,
                state: Arc::new(Mutex::new(CompressionState::default())),
            };
        }
        let bar = ProgressBar::new_spinner();
        let template = if colors_enabled() {
            "{spinner:.green} {prefix:>12} {wide_msg} | {elapsed_precise}"
        } else {
            "{spinner} {prefix:>12} {wide_msg} | {elapsed_precise}"
        };
        let style = ProgressStyle::with_template(template)
            .unwrap_or_else(|_| ProgressStyle::default_spinner());
        bar.set_style(style);
        bar.set_prefix("Restoring");
        bar.enable_steady_tick(Duration::from_millis(80));
        Self {
            bar: Some(bar),
            state: Arc::new(Mutex::new(CompressionState::default())),
        }
    }

    pub fn inc(&self, n: u64) {
        record_input(&self.bar, &self.state, n);
    }

    pub fn set_message(&self, msg: impl Display) {
        // Formatting the member name and sanitizing it costs two allocations
        // and a scan of the path. With no bar to draw, nothing ever reads the
        // result -- so do not build it. On a 391k-member restore this was
        // ~800k allocations thrown away.
        if self.bar.is_none() {
            return;
        }
        set_current(&self.bar, &self.state, safe_message(&msg.to_string()));
    }

    pub fn set_phase(&self, phase: impl Into<String>) {
        if let Some(bar) = &self.bar {
            bar.set_prefix(phase.into());
        }
    }

    /// Write a verbose line above the live bar. `indicatif` redraws the bar
    /// afterwards, so it remains visible at the bottom of the terminal.
    pub fn log_entry(&self, job: &Job, name: impl Display, size: Option<u64>) {
        if job.verbosity() == 0 {
            return;
        }
        let line = if job.verbosity() >= 2 {
            match size {
                Some(n) => format!("{n}\t{name}"),
                None => name.to_string(),
            }
        } else {
            name.to_string()
        };
        if let Some(bar) = &self.bar {
            bar.println(safe_message(&line));
        } else {
            let _ = writeln!(io::stderr(), "{line}");
        }
    }

    pub fn reader<R: Read>(&self, reader: R) -> ProgressReader<R> {
        ProgressReader {
            inner: reader,
            bar: self.bar.clone(),
            state: Arc::clone(&self.state),
        }
    }

    pub fn writer<W: Write>(&self, writer: W) -> ProgressWriter<W> {
        ProgressWriter {
            inner: writer,
            bar: self.bar.clone(),
            state: Arc::clone(&self.state),
        }
    }

    fn refresh(&self) {
        refresh(&self.bar, &self.state);
    }
}

fn record_input(bar: &Option<ProgressBar>, state: &Arc<Mutex<CompressionState>>, n: u64) {
    if bar.is_none() {
        return;
    }
    state.lock().expect("progress state poisoned").uncompressed += n;
    refresh(bar, state);
}

fn record_output(bar: &Option<ProgressBar>, state: &Arc<Mutex<CompressionState>>, n: u64) {
    if bar.is_none() {
        return;
    }
    state.lock().expect("progress state poisoned").compressed += n;
    refresh(bar, state);
}

fn set_current(bar: &Option<ProgressBar>, state: &Arc<Mutex<CompressionState>>, current: String) {
    state.lock().expect("progress state poisoned").current = current;
    refresh(bar, state);
}

fn refresh(bar: &Option<ProgressBar>, state: &Arc<Mutex<CompressionState>>) {
    let Some(bar) = bar else {
        return;
    };
    let state = state.lock().expect("progress state poisoned");
    let current = (!state.current.is_empty()).then(|| format!(" | {}", state.current));
    let ratio = if state.uncompressed == 0 {
        "—".to_string()
    } else {
        format!(
            "{:.1}%",
            state.compressed as f64 * 100.0 / state.uncompressed as f64
        )
    };
    bar.set_message(format!(
        "{} input → {} archive ({ratio}){}",
        HumanBytes(state.uncompressed),
        HumanBytes(state.compressed),
        current.unwrap_or_default()
    ));
}

impl Drop for Progress {
    fn drop(&mut self) {
        if let Some(bar) = self.bar.take() {
            // Keep the completed bar in the scrollback. In particular,
            // `finish_and_clear` also clears the lines emitted via `println`,
            // which would make `--verbose` appear to do nothing.
            bar.finish();
            // Move subsequent diagnostics (such as the completion receipt)
            // below the persisted bar.
            eprintln!();
        }
    }
}

fn enabled(quiet: bool) -> bool {
    !quiet && io::stderr().is_terminal()
}

fn colors_enabled() -> bool {
    std::env::var_os("NO_COLOR").is_none()
}

/// Archive member names are untrusted. Keep terminal control characters from
/// turning a single-line progress display into spoofed output.
fn safe_message(value: &str) -> String {
    value
        .chars()
        .map(|character| match character {
            '\n' => '␊',
            '\r' => '␍',
            '\t' => '⇥',
            character if character.is_control() => '�',
            character => character,
        })
        .collect()
}

/// A reader that advances a byte progress bar as the encoder consumes input.
pub struct ProgressReader<R> {
    inner: R,
    bar: Option<ProgressBar>,
    state: Arc<Mutex<CompressionState>>,
}

impl<R: Read> Read for ProgressReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let bytes = self.inner.read(buf)?;
        record_input(&self.bar, &self.state, bytes as u64);
        Ok(bytes)
    }
}

/// Counts archive bytes emitted by a compressor while forwarding writes.
pub struct ProgressWriter<W> {
    inner: W,
    bar: Option<ProgressBar>,
    state: Arc<Mutex<CompressionState>>,
}

impl<W> ProgressWriter<W> {
    pub fn into_inner(self) -> W {
        self.inner
    }
}

impl<W: Write> Write for ProgressWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let bytes = self.inner.write(buf)?;
        record_output(&self.bar, &self.state, bytes as u64);
        Ok(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

impl<W: Seek> Seek for ProgressWriter<W> {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.inner.seek(position)
    }
}

#[cfg(test)]
mod tests {
    use super::{CompressionState, Progress, safe_message};
    use indicatif::ProgressBar;
    use std::io::{Read, Write};
    use std::sync::{Arc, Mutex};

    #[test]
    fn progress_messages_cannot_escape_their_line() {
        assert_eq!(safe_message("good\nbad\r\t\u{1b}"), "good␊bad␍⇥�");
    }

    #[test]
    fn progress_tracks_input_and_archive_bytes() {
        let bar = ProgressBar::hidden();
        let progress = Progress {
            bar: Some(bar.clone()),
            state: Arc::new(Mutex::new(CompressionState::default())),
        };
        let mut reader = progress.reader(&b"archive"[..]);
        let mut output = Vec::new();
        reader.read_to_end(&mut output).unwrap();
        let mut writer = progress.writer(Vec::new());
        writer.write_all(b"zip").unwrap();
        assert_eq!(output, b"archive");
        let state = progress.state.lock().unwrap();
        assert_eq!(state.uncompressed, 7);
        assert_eq!(state.compressed, 3);
    }
}
