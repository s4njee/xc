//! Terminal rendering of the engine's progress reports: live File and Total
//! rows on a terminal, periodic log lines otherwise, and a final summary.

use console::{Term, measure_text_width, style, truncate_str};
use indicatif::{MultiProgress, ProgressBar, ProgressDrawTarget, ProgressStyle};
use std::io::{self, IsTerminal, Write};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use xc_core::progress::{Event, Meter, Observer, Phase, Progress};

const LABEL: usize = 6; // "File  " or "Total "
const MIN_BAR: usize = 12;
const FRAME: Duration = Duration::from_millis(80);
const LOG_INTERVAL: Duration = Duration::from_millis(750);

#[derive(Clone, Copy, Debug, Default, clap::ValueEnum)]
pub enum Mode {
    #[default]
    Auto,
    Always,
    Never,
}

/// Renders progress on standard error. Dropping the last handle clears the bars.
struct Terminal(Mutex<State>);

struct Bars {
    terminal: Term,
    multi: MultiProgress,
    file: ProgressBar,
    total: ProgressBar,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Layout {
    Text,
    Indeterminate,
    Bar,
}

struct Row {
    message: String,
    layout: Layout,
    done: u64,
    expected: Option<u64>,
}

impl Row {
    fn text(message: String) -> Self {
        Self {
            message,
            layout: Layout::Text,
            done: 0,
            expected: None,
        }
    }

    fn render(self, label: &str, width: usize) -> String {
        match self.layout {
            Layout::Bar => {
                let cells = width.saturating_sub(3 + measure_text_width(&self.message));
                let len = self.expected.unwrap_or(0);
                let filled = if len == 0 {
                    0
                } else {
                    (u128::from(self.done) * cells as u128 / u128::from(len)).min(cells as u128)
                        as usize
                };
                let in_progress = style("█".repeat(filled)).cyan().for_stderr();
                let remaining = style("░".repeat(cells - filled)).blue().for_stderr();
                format!("{label}[{in_progress}{remaining}] {}", self.message)
            }
            Layout::Indeterminate => format!("{label}· {}", self.message),
            Layout::Text => format!("{label}{}", self.message),
        }
    }
}

impl Bars {
    fn new(terminal: Term) -> Self {
        let multi = MultiProgress::with_draw_target(ProgressDrawTarget::stderr_with_hz(15));
        let file = multi.add(ProgressBar::new_spinner());
        let total = multi.add(ProgressBar::new_spinner());
        // A single pre-sized message per row avoids rendering half-updated
        // width/style pairs during a redraw, especially on a narrow terminal.
        for bar in [&file, &total] {
            bar.set_style(ProgressStyle::with_template("{msg}").expect("static progress style"));
        }
        Self {
            terminal,
            multi,
            file,
            total,
        }
    }

    fn draw(&self, file: Row, total: Row, width: usize, force: bool) {
        self.file.set_message(file.render("File  ", width));
        self.total.set_message(total.render("Total ", width));
        if force {
            self.total.force_draw();
        }
    }

    fn clear(self) {
        let _ = self.multi.clear();
        self.multi.set_draw_target(ProgressDrawTarget::hidden());
    }
}

struct State {
    bars: Option<Bars>,
    meter: Meter,
    drawn_at: Instant,
}

impl Drop for State {
    fn drop(&mut self) {
        self.clear();
    }
}

/// Start rendering progress on standard error, as `mode` and the terminal allow.
/// Returns an inactive handle when nothing should be shown.
pub fn terminal(mode: Mode) -> Progress {
    let tty = io::stderr().is_terminal();
    if matches!(mode, Mode::Never) || matches!(mode, Mode::Auto) && !tty {
        return Progress::default();
    }
    let terminal = Term::stderr();
    let bars = (tty && std::env::var_os("TERM").is_none_or(|term| term != "dumb"))
        .then(|| Bars::new(terminal));
    let now = Instant::now();
    let mut state = State {
        bars,
        meter: Meter::new(now),
        drawn_at: now,
    };
    state.draw(true);
    Progress::new(Arc::new(Terminal(Mutex::new(state))))
}

impl Terminal {
    fn with(&self, f: impl FnOnce(&mut State)) {
        // A panic while drawing must not silence later progress.
        f(&mut self
            .0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()));
    }
}

impl Observer for Terminal {
    fn event(&self, event: Event) {
        self.with(|s| {
            let first_entry = s.meter.entry.is_none();
            let input = s.meter.input;
            s.meter.apply(&event, Instant::now());
            match event {
                Event::EntryStarted { .. } => s.draw(first_entry),
                Event::EntryFinished { .. } => s.draw(false),
                // Output alone and an external helper's final count wait for
                // the next frame.
                Event::Bytes { .. } if s.meter.input != input && !s.meter.external => {
                    s.draw(false);
                }
                // Reading starts right after the totals; the first entry draws.
                Event::Phase(Phase::Compressing) => {}
                Event::Phase(_) => s.draw(true),
                Event::Finished(_) => s.summary(),
                _ => {}
            }
        });
    }
}

impl State {
    fn summary(&mut self) {
        let meter = &self.meter;
        let rate = meter.average_rate(Instant::now());
        let summary = format!(
            "{} in → {} out  {}  ratio {}",
            amount(meter.input),
            amount(meter.output),
            rate_text(rate, false),
            ratio(meter.input, meter.output),
        );
        let width = self.bars.as_ref().map(|bars| columns(&bars.terminal));
        let (input, output) = (meter.input, meter.output);
        self.clear();
        let mut stderr = io::stderr().lock();
        if let Some(width) = width.filter(|&width| width >= 16) {
            // Keep the final byte counts and ratio on terminals where
            // the full summary is wider than one row. Never truncate data.
            let mut line = String::new();
            for field in [
                format!("{} in", amount(input)),
                format!("{} out", amount(output)),
                rate_text(rate, false),
                format!("ratio {}", ratio(input, output)),
            ] {
                if !line.is_empty()
                    && measure_text_width(&line) + 2 + measure_text_width(&field) > width
                {
                    let _ = writeln!(stderr, "{line}");
                    line.clear();
                }
                if !line.is_empty() {
                    line.push_str("  ");
                }
                line.push_str(&field);
            }
            let _ = writeln!(stderr, "{line}");
        } else {
            let _ = writeln!(stderr, "{summary}");
        }
    }

    fn clear(&mut self) {
        if let Some(bars) = self.bars.take() {
            bars.clear();
        }
    }

    fn draw(&mut self, force: bool) {
        let now = Instant::now();
        let interval = if self.bars.is_some() {
            FRAME
        } else {
            LOG_INTERVAL
        };
        if !force && now.duration_since(self.drawn_at) < interval {
            return;
        }
        self.drawn_at = now;
        self.meter.sample(now);
        let phase = self.meter.phase.label();

        if let Some(bars) = &self.bars {
            let width = columns(&bars.terminal).saturating_sub(LABEL);
            let file = file_row(&self.meter, width);
            let total = total_row(&self.meter, width);
            bars.draw(file, total, width, force);
        } else {
            let file = file_row(&self.meter, 100);
            let total = total_row(&self.meter, 100);
            let _ = writeln!(
                io::stderr().lock(),
                "File {}\nTotal {}  {}",
                file.message,
                phase,
                total.message
            );
        }
    }
}

fn columns(terminal: &Term) -> usize {
    // Avoid the terminal's right-margin autowrap when indicatif rewinds lines.
    usize::from(terminal.size().1).saturating_sub(1)
}

fn file_row(meter: &Meter, width: usize) -> Row {
    let Some(file) = &meter.entry else {
        let mut row = Row::text(truncate_str(meter.phase.label(), width, "…").into_owned());
        if measure_text_width(&row.message) + 2 <= width {
            row.layout = Layout::Indeterminate;
        }
        return row;
    };

    let bytes = size_progress(file.read, file.expected);
    let compact = compact_progress(file.read, file.expected);
    let (layout, bytes, message_width) =
        if file.expected.is_some() && measure_text_width(&bytes) + MIN_BAR + 7 <= width {
            (Layout::Bar, bytes, width - MIN_BAR)
        } else if file.expected.is_some() && measure_text_width(&compact) + MIN_BAR + 7 <= width {
            (Layout::Bar, compact, width - MIN_BAR)
        } else if measure_text_width(&bytes) + 8 <= width {
            (Layout::Text, bytes, width)
        } else {
            (Layout::Text, compact, width)
        };
    let status = if file.done && measure_text_width(&bytes) + 12 <= message_width {
        " ✓"
    } else {
        ""
    };
    let name_width =
        message_width.saturating_sub(measure_text_width(&bytes) + measure_text_width(status) + 2);
    let full_name: String = file
        .path
        .to_string_lossy()
        .chars()
        .flat_map(char::escape_debug)
        .collect();
    let name = if measure_text_width(&full_name) > name_width {
        let leaf = full_name.rsplit('/').next().unwrap_or(&full_name);
        truncate_str(leaf, name_width, "…")
    } else {
        full_name.as_str().into()
    };
    let message = if name.is_empty() {
        truncate_str(&bytes, message_width, "…").into_owned()
    } else {
        format!("{name}  {bytes}{status}")
    };
    Row {
        message,
        layout,
        done: file.read,
        expected: file.expected,
    }
}

fn total_row(meter: &Meter, width: usize) -> Row {
    if meter.external {
        let message = if width >= 32 {
            "live rate and ratio unavailable"
        } else {
            "rate —  ratio —"
        };
        let mut row = Row::text(truncate_str(message, width, "…").into_owned());
        if measure_text_width(&row.message) + 2 <= width {
            row.layout = Layout::Indeterminate;
        }
        return row;
    }

    let percent = meter
        .percent()
        .map_or_else(String::new, |p| format!("{p}%  "));
    let provisional = live_ratio(meter);
    let bytes = size_progress(meter.input, meter.expected);
    let rate = rate_text(meter.rate, false);
    let compact_rate = rate_text(meter.rate, true);
    let full = format!("{bytes}  {percent}{rate}  ratio {provisional}");
    let compact_bytes = compact_progress(meter.input, meter.expected);
    let compact = format!("{compact_bytes} {percent}{compact_rate} {provisional}");
    let minimum = format!("{percent}{compact_rate}  {provisional}");
    let essentials = format!("{compact_rate}  {provisional}");
    let possible_bar = meter.expected.is_some();
    for (message, layout) in [
        (&full, Layout::Bar),
        (&compact, Layout::Bar),
        (&full, Layout::Text),
        (&compact, Layout::Text),
        (&minimum, Layout::Text),
        (&essentials, Layout::Text),
    ] {
        if layout == Layout::Bar && !possible_bar {
            continue;
        }
        let reserve = if layout == Layout::Bar { MIN_BAR } else { 0 };
        if measure_text_width(message) + reserve <= width {
            return Row {
                message: message.to_owned(),
                layout,
                done: meter.input,
                expected: meter.expected,
            };
        }
    }
    Row::text(truncate_str(&essentials, width, "…").into_owned())
}

fn amount(bytes: u64) -> String {
    indicatif::HumanBytes(bytes).to_string()
}

fn compact_progress(bytes: u64, limit: Option<u64>) -> String {
    let largest = bytes.max(limit.unwrap_or(0));
    let units = ['B', 'K', 'M', 'G', 'T', 'P', 'E'];
    let unit = usize::try_from(largest.max(1).ilog2() / 10).unwrap();
    let scale = (1u64 << (10 * unit)) as f64;
    let number = |value: u64| {
        if unit == 0 {
            value.to_string()
        } else {
            let number = format!("{:.1}", value as f64 / scale);
            number.strip_suffix(".0").unwrap_or(&number).to_owned()
        }
    };
    let unit = units[unit];
    match limit {
        Some(limit) => format!("{}/{}{unit}", number(bytes), number(limit)),
        None => format!("{}{unit}", number(bytes)),
    }
}

fn size_progress(bytes: u64, limit: Option<u64>) -> String {
    limit.map_or_else(
        || amount(bytes),
        |limit| format!("{}/{}", amount(bytes), amount(limit)),
    )
}

fn rate_text(bytes: Option<f64>, compact: bool) -> String {
    let value = bytes.map_or_else(
        || "—".to_owned(),
        |bytes| format!("{:.1}", bytes / (1024.0 * 1024.0)),
    );
    if compact {
        format!("{value}MiB/s")
    } else {
        format!("{value} MiB/s")
    }
}

/// The provisional ratio while encoders may still buffer output.
fn live_ratio(meter: &Meter) -> String {
    if meter.live_ratio().is_some() {
        format!("~{}", ratio(meter.input, meter.output))
    } else {
        "—".into()
    }
}

fn ratio(input: u64, output: u64) -> String {
    if input == 0 {
        "—".into()
    } else {
        format!("{:.1}%", 100.0 * output as f64 / input as f64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use xc_core::progress::{EntryOutcome, SAMPLE};

    fn meter(events: &[Event]) -> Meter {
        let start = Instant::now();
        let mut meter = Meter::new(start);
        for event in events {
            meter.apply(event, start);
        }
        meter
    }

    fn entry(id: u64, path: &str, size: u64) -> Event {
        Event::EntryStarted {
            id,
            path: PathBuf::from(path),
            size: Some(size),
        }
    }

    #[test]
    fn percent_and_ratios_render_as_before() {
        let totals = Event::Totals {
            entries: None,
            bytes: Some(1_000),
        };
        let mut meter = meter(&[totals, entry(1, "empty", 0)]);
        assert!(total_row(&meter, 100).message.contains("0%"));
        assert_eq!(live_ratio(&meter), "—");
        let now = meter.started;
        meter.apply(&entry(2, "last", 1_000), now);
        meter.apply(
            &Event::Bytes {
                input: 1_000,
                output: 55,
            },
            now,
        );
        meter.sample(now + SAMPLE);
        assert_eq!(live_ratio(&meter), "~5.5%");
        let row = total_row(&meter, 100).message;
        assert!(row.contains("100%") && row.contains("MiB/s"), "{row}");
        meter.apply(
            &Event::EntryFinished {
                id: 2,
                outcome: EntryOutcome::Done,
                entries_done: 2,
            },
            now,
        );
        assert!(file_row(&meter, 100).message.ends_with(" ✓"));
        assert_eq!(ratio(1_000, 60), "6.0%");
    }

    #[test]
    fn narrow_frames_preserve_rate_and_ratio_without_wrapping() {
        let expected = 6 * 1024 * 1024;
        let mut meter = meter(&[
            Event::Totals {
                entries: None,
                bytes: Some(expected),
            },
            entry(1, "nesting/deep/nested/漢字-emoji-👋-payload", expected),
            Event::Bytes {
                input: 3 * 1024 * 1024,
                output: 2 * 1024 * 1024,
            },
        ]);
        meter.rate = Some(24.7 * 1024.0 * 1024.0);
        for columns in [36, 50, 80, 104] {
            let width = columns - LABEL - 1;
            let one = file_row(&meter, width).render("File  ", width);
            let two = total_row(&meter, width).render("Total ", width);
            assert!(measure_text_width(&one) < columns, "{one}");
            assert!(measure_text_width(&two) < columns, "{two}");
            assert!(
                two.contains("50%") && two.contains("MiB/s") && two.contains("~66.7%"),
                "{two}"
            );
            if columns >= 80 {
                assert!(one.contains('█') && two.contains('█'));
            }
        }
    }
}
