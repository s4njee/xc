use console::{Term, measure_text_width, style, truncate_str};
use indicatif::{MultiProgress, ProgressBar, ProgressDrawTarget, ProgressStyle};
use std::cell::RefCell;
use std::io::{self, IsTerminal, Read, Write};
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

const LABEL: usize = 6; // "File  " or "Total "
const MIN_BAR: usize = 12;
const FRAME: Duration = Duration::from_millis(80);
const LOG_INTERVAL: Duration = Duration::from_millis(750);
const SAMPLE: Duration = Duration::from_millis(120);

#[derive(Clone, Copy, Debug, Default, clap::ValueEnum)]
pub enum Mode {
    #[default]
    Auto,
    Always,
    Never,
}

#[derive(Clone, Default)]
pub struct Progress(Option<Rc<RefCell<State>>>);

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
    counters: Counters,
    start: Instant,
    drawn_at: Instant,
    phase: &'static str,
    external: bool,
}

impl Drop for State {
    fn drop(&mut self) {
        self.clear();
    }
}

struct ActiveFile {
    name: String,
    read: u64,
    expected: Option<u64>,
    verified: bool,
}

struct Counters {
    output: u64,
    input: u64,
    expected: Option<u64>,
    file: Option<ActiveFile>,
    sampled_at: Instant,
    sampled_bytes: u64,
    rate: Option<f64>,
}

impl Counters {
    fn new(now: Instant) -> Self {
        Self {
            output: 0,
            input: 0,
            expected: None,
            file: None,
            sampled_at: now,
            sampled_bytes: 0,
            rate: None,
        }
    }

    fn file(&mut self, name: String, expected: Option<u64>) {
        self.file = Some(ActiveFile {
            name,
            read: 0,
            expected,
            verified: false,
        });
    }

    fn input(&mut self, n: u64) {
        self.input += n;
        if let Some(file) = &mut self.file {
            file.read += n;
        }
    }

    fn verified(&mut self) {
        if let Some(file) = &mut self.file {
            debug_assert!(file.expected.is_none_or(|expected| expected == file.read));
            file.verified = true;
        }
    }

    fn sample(&mut self, now: Instant) {
        let elapsed = now.duration_since(self.sampled_at);
        if elapsed >= SAMPLE && self.input != self.sampled_bytes {
            let sample = (self.input - self.sampled_bytes) as f64 / elapsed.as_secs_f64();
            self.rate = Some(self.rate.map_or(sample, |old| old * 0.7 + sample * 0.3));
            self.sampled_bytes = self.input;
            self.sampled_at = now;
        }
    }

    fn percent(&self) -> Option<String> {
        self.expected
            .filter(|&expected| expected > 0)
            .map(|expected| {
                format!(
                    "{}%",
                    (u128::from(self.input) * 100 / u128::from(expected)).min(100)
                )
            })
    }

    fn live_ratio(&self) -> String {
        if self.input == 0 || self.output == 0 {
            "—".into()
        } else {
            format!("~{}", ratio(self.input, self.output))
        }
    }
}

impl Progress {
    pub fn new(mode: Mode) -> Self {
        let tty = io::stderr().is_terminal();
        if matches!(mode, Mode::Never) || matches!(mode, Mode::Auto) && !tty {
            return Self::default();
        }
        let terminal = Term::stderr();
        let bars = (tty && std::env::var_os("TERM").is_none_or(|term| term != "dumb"))
            .then(|| Bars::new(terminal));
        let now = Instant::now();
        let result = Self(Some(Rc::new(RefCell::new(State {
            bars,
            counters: Counters::new(now),
            start: now,
            drawn_at: now,
            phase: "Scanning",
            external: false,
        }))));
        result.with(|s| s.draw(true));
        result
    }

    fn with(&self, f: impl FnOnce(&mut State)) {
        if let Some(state) = &self.0 {
            f(&mut state.borrow_mut());
        }
    }

    pub fn start(&self, total: Option<u64>) {
        self.with(|s| {
            s.counters.expected = total;
            s.phase = "Compressing";
            s.start = Instant::now();
            s.counters.sampled_at = s.start;
        });
    }

    pub fn file(&self, path: &Path, size: Option<u64>) {
        self.with(|s| {
            let first = s.counters.file.is_none();
            let name = path
                .to_string_lossy()
                .chars()
                .flat_map(char::escape_debug)
                .collect();
            s.counters.file(name, size);
            s.draw(first);
        });
    }

    pub fn file_done(&self) {
        self.with(|s| {
            s.counters.verified();
            s.draw(false);
        });
    }

    fn add_input(&self, bytes: u64) {
        if bytes != 0 {
            self.with(|s| {
                s.counters.input(bytes);
                s.draw(false);
            });
        }
    }

    pub fn external_input(&self, bytes: u64) {
        self.with(|s| {
            debug_assert!(s.external);
            s.counters.input = bytes;
        });
    }

    fn add_output(&self, bytes: u64) {
        self.with(|s| s.counters.output += bytes);
    }

    pub fn phase(&self, phase: &'static str) {
        self.with(|s| s.phase(phase));
    }

    pub fn external(&self, phase: &'static str) {
        self.with(|s| {
            s.external = true;
            s.phase(phase);
        });
    }

    pub fn finish(&self) {
        self.with(|s| {
            let counters = &s.counters;
            let rate = if s.external {
                None
            } else {
                Some(counters.input as f64 / s.start.elapsed().as_secs_f64().max(0.001))
            };
            let summary = format!(
                "{} in → {} out  {}  ratio {}",
                amount(counters.input),
                amount(counters.output),
                rate_text(rate, false),
                ratio(counters.input, counters.output),
            );
            let width = s.bars.as_ref().map(|bars| columns(&bars.terminal));
            s.clear();
            let mut stderr = io::stderr().lock();
            if let Some(width) = width.filter(|&width| width >= 16) {
                // Keep the final byte counts and ratio on terminals where
                // the full summary is wider than one row. Never truncate data.
                let mut line = String::new();
                for field in [
                    format!("{} in", amount(s.counters.input)),
                    format!("{} out", amount(s.counters.output)),
                    rate_text(rate, false),
                    format!("ratio {}", ratio(s.counters.input, s.counters.output)),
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
        });
    }

    pub fn reader<R>(&self, inner: R) -> Input<R> {
        Input {
            inner,
            progress: self.clone(),
        }
    }

    pub fn writer<W>(&self, inner: W) -> Output<W> {
        Output {
            inner,
            progress: self.clone(),
        }
    }
}

impl State {
    fn phase(&mut self, phase: &'static str) {
        self.counters.file = None;
        self.phase = phase;
        self.draw(true);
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
        if !self.external {
            self.counters.sample(now);
        }

        if let Some(bars) = &self.bars {
            let width = columns(&bars.terminal).saturating_sub(LABEL);
            let file = file_row(&self.counters, self.phase, width);
            let total = total_row(&self.counters, self.external, width);
            bars.draw(file, total, width, force);
        } else {
            let file = file_row(&self.counters, self.phase, 100);
            let total = total_row(&self.counters, self.external, 100);
            let _ = writeln!(
                io::stderr().lock(),
                "File {}\nTotal {}  {}",
                file.message,
                self.phase,
                total.message
            );
        }
    }
}

fn columns(terminal: &Term) -> usize {
    // Avoid the terminal's right-margin autowrap when indicatif rewinds lines.
    usize::from(terminal.size().1).saturating_sub(1)
}

fn file_row(counters: &Counters, phase: &str, width: usize) -> Row {
    let Some(file) = &counters.file else {
        let mut row = Row::text(truncate_str(phase, width, "…").into_owned());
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
    let status = if file.verified && measure_text_width(&bytes) + 12 <= message_width {
        " ✓"
    } else {
        ""
    };
    let name_width =
        message_width.saturating_sub(measure_text_width(&bytes) + measure_text_width(status) + 2);
    let name = if measure_text_width(&file.name) > name_width {
        let leaf = file.name.rsplit('/').next().unwrap_or(&file.name);
        truncate_str(leaf, name_width, "…")
    } else {
        file.name.as_str().into()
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

fn total_row(counters: &Counters, external: bool, width: usize) -> Row {
    if external {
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

    let percent = counters
        .percent()
        .map_or_else(String::new, |p| format!("{p}  "));
    let provisional = counters.live_ratio();
    let bytes = size_progress(counters.input, counters.expected);
    let rate = rate_text(counters.rate, false);
    let compact_rate = rate_text(counters.rate, true);
    let full = format!("{bytes}  {percent}{rate}  ratio {provisional}");
    let compact_bytes = compact_progress(counters.input, counters.expected);
    let compact = format!("{compact_bytes} {percent}{compact_rate} {provisional}");
    let minimum = format!("{percent}{compact_rate}  {provisional}");
    let essentials = format!("{compact_rate}  {provisional}");
    let possible_bar = counters.expected.is_some();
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
                done: counters.input,
                expected: counters.expected,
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

fn ratio(input: u64, output: u64) -> String {
    if input == 0 {
        "—".into()
    } else {
        format!("{:.1}%", 100.0 * output as f64 / input as f64)
    }
}

pub struct Input<R> {
    pub inner: R,
    progress: Progress,
}

impl<R: Read> Read for Input<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        crate::check_interrupt()?;
        let n = self.inner.read(buf)?;
        self.progress.add_input(n as u64);
        Ok(n)
    }
}

pub struct Output<W> {
    inner: W,
    progress: Progress,
}

impl<W: Write> Write for Output<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        crate::check_interrupt()?;
        let n = self.inner.write(buf)?;
        self.progress.add_output(n as u64);
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_file_and_output_counters_have_separate_lifetimes() {
        let start = Instant::now();
        let mut progress = Counters::new(start);
        progress.expected = Some(1_000);
        progress.file("empty".into(), Some(0));
        progress.verified();
        assert!(progress.file.as_ref().unwrap().verified);
        assert_eq!(progress.percent().as_deref(), Some("0%"));
        assert_eq!(progress.live_ratio(), "—");

        progress.file("first".into(), Some(999));
        progress.input(333);
        progress.sample(start + SAMPLE);
        assert!((progress.rate.unwrap() - 2_775.0).abs() < 0.001);
        progress.input(666);
        progress.sample(start + SAMPLE * 2);
        assert!((progress.rate.unwrap() - 3_607.5).abs() < 0.001);
        assert_eq!(progress.percent().as_deref(), Some("99%"));
        assert!(!progress.file.as_ref().unwrap().verified);
        progress.verified();

        progress.file("last".into(), Some(1));
        assert_eq!(progress.file.as_ref().unwrap().read, 0);
        assert_eq!(progress.input, 999);
        progress.input(1);
        progress.output = 55;
        assert_eq!(progress.percent().as_deref(), Some("100%"));
        assert!(!progress.file.as_ref().unwrap().verified);
        assert_eq!(progress.live_ratio(), "~5.5%");
        progress.verified();
        progress.output += 5;
        assert_eq!(ratio(progress.input, progress.output), "6.0%");
    }

    #[test]
    fn narrow_frames_preserve_rate_and_ratio_without_wrapping() {
        let mut progress = Counters::new(Instant::now());
        progress.expected = Some(6 * 1024 * 1024);
        progress.file(
            "nesting/deep/nested/漢字-emoji-👋-payload".into(),
            progress.expected,
        );
        progress.input(3 * 1024 * 1024);
        progress.output = 2 * 1024 * 1024;
        progress.rate = Some(24.7 * 1024.0 * 1024.0);
        for columns in [36, 50, 80, 104] {
            let width = columns - LABEL - 1;
            let one = file_row(&progress, "Compressing", width).render("File  ", width);
            let two = total_row(&progress, false, width).render("Total ", width);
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
