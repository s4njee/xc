//! Record-level checkpoints for xct's tar streams.
use super::commands::CommandLine;
use super::{Action, Listing, Options, hooks, unquote};
use anyhow::{Context, Result, bail, ensure};
use std::cell::Cell;
use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::FromRawFd;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::ptr;
use std::sync::{
    Arc, Condvar, Mutex, MutexGuard,
    atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering},
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Config {
    interval: u64,
    actions: Vec<Step>,
    totals: bool,
    totals_signals: Vec<libc::c_int>,
}

enum Step {
    Dot,
    Bell,
    Echo(Option<Vec<u8>>),
    Exec(CommandLine),
    Tty(Vec<u8>),
    Sleep(Duration),
    Totals,
    Wait(libc::c_int),
}

impl Config {
    pub fn interval(&mut self, value: Option<&OsStr>) -> Result<()> {
        let Some(value) = value else {
            self.interval = 10;
            return Ok(());
        };
        let mut value = value.as_bytes();
        if let Some(rest) = value.strip_prefix(b".") {
            self.actions.push(Step::Dot);
            value = rest;
        }
        let value = std::str::from_utf8(value).context("--checkpoint value is not an integer")?;
        let parsed = if let Some(hex) = value
            .strip_prefix("0x")
            .or_else(|| value.strip_prefix("0X"))
        {
            u64::from_str_radix(hex, 16)
        } else if value.len() > 1 && value.starts_with('0') {
            u64::from_str_radix(value, 8)
        } else if value.is_empty() {
            Ok(0)
        } else {
            value.parse()
        };
        self.interval = parsed.context("--checkpoint value is not an integer")?;
        Ok(())
    }

    pub fn action(&mut self, raw: &OsStr) -> Result<()> {
        let bytes = raw.as_bytes();
        let (name, value) = bytes
            .iter()
            .position(|&byte| byte == b'=')
            .map_or((bytes, None), |pos| {
                (&bytes[..pos], Some(&bytes[pos + 1..]))
            });
        let text = |value: &[u8]| {
            let bytes = if value.len() >= 2
                && matches!(value[0], b'"' | b'\'')
                && value.last() == value.first()
            {
                &value[1..value.len() - 1]
            } else {
                value
            };
            unquote(bytes).into_owned()
        };
        let step = match (name, value) {
            (b"dot" | b".", None) => Step::Dot,
            (b"bell", None) => Step::Bell,
            (b"echo", None) => Step::Echo(None),
            (b"echo", Some(value)) => Step::Echo(Some(text(value))),
            (b"exec", Some(value)) => Step::Exec(CommandLine(OsString::from_vec(text(value)))),
            (b"ttyout", Some(value)) => Step::Tty(text(value)),
            (b"sleep", Some(value)) => {
                let value = std::str::from_utf8(value)?;
                let seconds = if value.is_empty() {
                    0
                } else {
                    value.parse().context("not a valid checkpoint timeout")?
                };
                Step::Sleep(Duration::from_secs(seconds))
            }
            (b"totals", None) => Step::Totals,
            (b"wait", Some(value)) => Step::Wait(signal_number(value)?),
            _ => bail!("{}: unknown checkpoint action", raw.to_string_lossy()),
        };
        self.actions.push(step);
        Ok(())
    }

    pub fn totals(&mut self, value: Option<&OsStr>) -> Result<()> {
        if let Some(value) = value {
            let number = signal_number(value.as_bytes())?;
            if !self.totals_signals.contains(&number) {
                self.totals_signals.push(number);
            }
        } else {
            self.totals = true;
        }
        Ok(())
    }

    fn rate(&self) -> u64 {
        if self.interval == 0 && !self.actions.is_empty() {
            10
        } else {
            self.interval
        }
    }

    pub fn active(&self) -> bool {
        self.rate() > 0 || self.totals || !self.totals_signals.is_empty()
    }
}

fn signal_number(value: &[u8]) -> Result<libc::c_int> {
    Ok(match value.strip_prefix(b"SIG").unwrap_or(value) {
        b"USR1" => libc::SIGUSR1,
        b"USR2" => libc::SIGUSR2,
        b"HUP" => libc::SIGHUP,
        b"INT" => libc::SIGINT,
        b"QUIT" => libc::SIGQUIT,
        _ => bail!("Unknown signal name: {}", String::from_utf8_lossy(value)),
    })
}

static REPORT_PENDING: AtomicBool = AtomicBool::new(false);
static REPORT_SLOT: Mutex<()> = Mutex::new(());

extern "C" fn request_totals(_signal: libc::c_int) {
    // A signal handler must not allocate, acquire a lock, or format output.
    REPORT_PENDING.store(true, Ordering::Relaxed);
}

struct Handlers {
    installed: Vec<(libc::c_int, libc::sigaction)>,
    _slot: MutexGuard<'static, ()>,
}

impl Handlers {
    fn install(signals: &[libc::c_int]) -> Result<Self> {
        let slot = REPORT_SLOT
            .try_lock()
            .map_err(|_| anyhow::anyhow!("another archive signal reporter is active"))?;
        let mut guard = Self {
            installed: Vec::with_capacity(signals.len()),
            _slot: slot,
        };
        REPORT_PENDING.store(false, Ordering::Relaxed);
        for &signal in signals {
            // SAFETY: Both sigaction structures remain live during the call.
            // request_totals is a C ABI function containing only an atomic store.
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                let mut previous: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = request_totals as *const () as _;
                action.sa_flags = libc::SA_RESTART;
                libc::sigemptyset(&mut action.sa_mask);
                if libc::sigaction(signal, &action, &mut previous) != 0 {
                    return Err(io::Error::last_os_error())
                        .context("installing totals signal handler");
                }
                guard.installed.push((signal, previous));
            }
        }
        Ok(guard)
    }
}

impl Drop for Handlers {
    fn drop(&mut self) {
        for (signal, previous) in self.installed.drain(..).rev() {
            // SAFETY: Restore the disposition returned for this signal by sigaction.
            unsafe {
                libc::sigaction(signal, &previous, ptr::null_mut());
            }
        }
    }
}

struct Reporter {
    control: Arc<(Mutex<bool>, Condvar)>,
    worker: Option<JoinHandle<()>>,
    _handlers: Handlers,
}

impl Reporter {
    fn start(config: &Config, totals: Arc<Totals>, started: Instant) -> Result<Option<Self>> {
        let signals = config
            .totals_signals
            .iter()
            .copied()
            .filter(|signal| {
                !config
                    .actions
                    .iter()
                    .any(|step| matches!(step, Step::Wait(waiting) if waiting == signal))
            })
            .collect::<Vec<_>>();
        if signals.is_empty() {
            return Ok(None);
        }
        // SAFETY: Duplicate the existing stderr descriptor. The returned copy is
        // uniquely owned and closes automatically, including on spawn errors.
        let descriptor = unsafe { libc::fcntl(libc::STDERR_FILENO, libc::F_DUPFD_CLOEXEC, 3) };
        if descriptor < 0 {
            return Err(io::Error::last_os_error()).context("opening totals stream");
        }
        let mut stderr = unsafe { File::from_raw_fd(descriptor) };
        let handlers = Handlers::install(&signals)?;
        let control = Arc::new((Mutex::new(false), Condvar::new()));
        let worker_control = control.clone();
        let worker = thread::Builder::new()
            .name("xct-totals".into())
            .spawn(move || {
                loop {
                    let (lock, wake) = &*worker_control;
                    let Ok(stopping) = lock.lock() else {
                        return;
                    };
                    let Ok((stopping, _)) =
                        wake.wait_timeout_while(stopping, Duration::from_millis(20), |stop| !*stop)
                    else {
                        return;
                    };
                    let stop = *stopping;
                    drop(stopping);
                    if REPORT_PENDING.swap(false, Ordering::Relaxed) {
                        let line = totals.summary(started);
                        let _ = writeln!(stderr, "{line}");
                    }
                    if stop {
                        break;
                    }
                }
            })?;
        Ok(Some(Self {
            control,
            worker: Some(worker),
            _handlers: handlers,
        }))
    }
}

impl Drop for Reporter {
    fn drop(&mut self) {
        let (lock, wake) = &*self.control;
        if let Ok(mut stopping) = lock.lock() {
            *stopping = true;
            wake.notify_one();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

struct Waiting {
    set: libc::sigset_t,
    previous: libc::sigset_t,
}

impl Waiting {
    fn for_steps(steps: &[Step]) -> io::Result<Option<Self>> {
        if !steps.iter().any(|step| matches!(step, Step::Wait(_))) {
            return Ok(None);
        }
        // SAFETY: Both sigsets are allocated locally. pthread_sigmask initializes
        // the previous set, which is restored on this thread by Drop.
        unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            let mut previous: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&mut set);
            for step in steps {
                if let Step::Wait(signal) = step {
                    libc::sigaddset(&mut set, *signal);
                }
            }
            let code = libc::pthread_sigmask(libc::SIG_BLOCK, &set, &mut previous);
            if code != 0 {
                return Err(io::Error::from_raw_os_error(code));
            }
            Ok(Some(Self { set, previous }))
        }
    }

    fn wait(&self) -> io::Result<()> {
        let mut signal = 0;
        // SAFETY: Both pointers remain live. The waiting signals are already blocked.
        let code = unsafe { libc::sigwait(&self.set, &mut signal) };
        if code == 0 {
            Ok(())
        } else {
            Err(io::Error::from_raw_os_error(code))
        }
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        // SAFETY: This guard lives on the thread that saved its previous mask.
        unsafe {
            libc::pthread_sigmask(libc::SIG_SETMASK, &self.previous, ptr::null_mut());
        }
    }
}

pub(super) struct Run<'a> {
    config: &'a Config,
    archive: &'a Path,
    subcommand: &'static str,
    listing: &'a Listing,
    size: usize,
    format: Cell<&'static str>,
    number: Cell<u64>,
    totals: Arc<Totals>,
    draining: Cell<bool>,
    clean_tty: Cell<bool>,
    started: Instant,
    _reporter: Option<Reporter>,
    waiting: Option<Waiting>,
}

impl<'a> Run<'a> {
    pub fn new(
        options: &'a Options,
        archive: &'a Path,
        action: Action,
        listing: &'a Listing,
    ) -> Result<Self> {
        let mode = match action {
            Action::Create | Action::Append | Action::Update | Action::Concatenate => {
                StatsMode::Write
            }
            Action::Delete => StatsMode::Delete,
            _ => StatsMode::Read,
        };
        let subcommand = match action {
            Action::Create => "-c",
            Action::Extract => "-x",
            Action::List => "-t",
            Action::Compare => "-d",
            Action::Append => "-r",
            Action::Update => "-u",
            Action::Concatenate => "-A",
            Action::Delete => "-D",
            Action::TestLabel => "--test-label",
        };
        let started = Instant::now();
        let totals = Arc::new(Totals::new(mode));
        let waiting = Waiting::for_steps(&options.checkpoint.actions)?;
        let reporter = Reporter::start(&options.checkpoint, totals.clone(), started)?;
        Ok(Self {
            config: &options.checkpoint,
            archive,
            subcommand,
            listing,
            size: options.record_size,
            format: Cell::new(hooks::format(options.style)),
            number: Cell::new(0),
            totals,
            draining: Cell::new(false),
            clean_tty: Cell::new(false),
            started,
            _reporter: reporter,
            waiting,
        })
    }

    pub fn set_format(&self, format: &'static str) {
        self.format.set(format);
    }

    pub fn begin_drain(&self) {
        self.draining.set(true);
    }

    pub fn resume_records(&self) {
        self.draining.set(false);
    }

    pub fn mark_delete_origin(&self, raw_prefix: Option<u64>) {
        // At the end of the initial scan GNU sets records_skipped to
        // records_read - 1, even if no output needs to be rewritten or the
        // last input record was short and didn't increment records_read.
        let read = self.totals.read.load(Ordering::Relaxed);
        let mut prefix = i128::from(read) - self.size as i128;
        if let Some(raw_prefix) = raw_prefix {
            // GNU switches to rewriting at the raw extension header. By
            // the time we decode the member, we may have read more records.
            prefix = prefix.min(i128::from(raw_prefix));
        }
        self.totals
            .prefix
            .store(i64::try_from(prefix).unwrap_or(i64::MAX), Ordering::Relaxed);
    }

    pub fn mark_unchanged_tape(&self) {
        let read = self.totals.read.load(Ordering::Relaxed);
        self.totals
            .prefix
            .store(i64::try_from(read).unwrap_or(i64::MAX), Ordering::Relaxed);
    }

    pub(super) fn before_record(&self, writing: bool) -> io::Result<()> {
        self.before_record_at(writing, self.archive)
    }

    pub(super) fn before_record_at(&self, writing: bool, archive: &Path) -> io::Result<()> {
        self.acted(writing, archive).map_err(io::Error::other)
    }

    fn acted(&self, writing: bool, archive: &Path) -> Result<()> {
        let number = self.number.get().saturating_add(1);
        self.number.set(number);
        if self.config.rate() == 0 || number % self.config.rate() != 0 {
            return Ok(());
        }
        let default_echo = [Step::Echo(None)];
        let steps = if self.config.actions.is_empty() {
            &default_echo[..]
        } else {
            &self.config.actions
        };
        for step in steps {
            match step {
                Step::Dot => {
                    let mut output = self.listing;
                    output.write_all(b".")?;
                    output.flush()?;
                }
                Step::Bell => self.tty_write(b"\x07")?,
                Step::Echo(text) => {
                    let mut err = io::stderr().lock();
                    err.write_all(b"xct: ")?;
                    let default: &[u8] = if writing {
                        b"Write checkpoint %u"
                    } else {
                        b"Read checkpoint %u"
                    };
                    err.write_all(&self.expand(text.as_deref().unwrap_or(default), 5, writing)?)?;
                    err.write_all(b"\n")?;
                }
                Step::Tty(text) => self.tty_write(&self.expand(text, 0, writing)?)?,
                Step::Sleep(duration) => std::thread::sleep(*duration),
                Step::Exec(command) => {
                    let mut env = hooks::base_env(archive, self.size, self.format.get());
                    env.push(("TAR_CHECKPOINT", number.to_string().into()));
                    env.push(("TAR_SUBCOMMAND", self.subcommand.into()));
                    let mut listing = self.listing;
                    listing.flush()?;
                    io::stdout().lock().flush()?;
                    io::stderr().lock().flush()?;
                    // GNU tar waits for the command but does not propagate its exit status.
                    command
                        .shell(&env)
                        .status()
                        .context("starting checkpoint command")?;
                }
                Step::Totals => {
                    writeln!(io::stderr().lock(), "{}", self.totals.summary(self.started))?
                }
                Step::Wait(_) => self.waiting.as_ref().expect("signals blocked").wait()?,
            }
        }
        Ok(())
    }

    pub(super) fn committed(&self, writing: bool, n: u64) {
        // The action's totals and the direction of a checkpoint can differ.
        // Append, update, concatenate, and create --verify show write totals
        // even at a checkpoint during the read phase.
        let counter = match (self.totals.mode, writing) {
            (StatsMode::Read | StatsMode::Delete, false) => &self.totals.read,
            (StatsMode::Write | StatsMode::Delete, true) => &self.totals.written,
            _ => return,
        };
        // Only the archiving thread updates each counter.
        counter.store(
            counter.load(Ordering::Relaxed).saturating_add(n),
            Ordering::Relaxed,
        );
    }

    fn tty_write(&self, bytes: &[u8]) -> io::Result<()> {
        if let Ok(mut tty) = OpenOptions::new().write(true).open("/dev/tty") {
            tty.write_all(bytes)?;
            tty.flush()?;
            if bytes.contains(&b'\r') {
                self.clean_tty.set(true);
            }
        }
        Ok(())
    }

    pub fn finish(&self) -> Result<()> {
        if self.clean_tty.get() {
            let mut clear = vec![b' '; width()];
            clear.push(b'\r');
            self.tty_write(&clear)?;
        }
        if self.config.totals {
            writeln!(io::stderr().lock(), "{}", self.totals.summary(self.started))?;
        }
        Ok(())
    }

    fn expand(&self, text: &[u8], initial_column: usize, writing: bool) -> Result<Vec<u8>> {
        let mut rest = text;
        let mut out = Vec::new();
        let mut column = initial_column;
        while let Some((&byte, tail)) = rest.split_first() {
            rest = tail;
            if byte != b'%' {
                out.push(byte);
                if byte == b'\r' {
                    column = 0;
                } else {
                    column += 1;
                }
                continue;
            }
            let Some(&first) = rest.first() else {
                out.push(b'%');
                break;
            };
            let mut argument = None;
            if first == b'{' {
                if let Some(end) = rest.iter().position(|&byte| byte == b'}') {
                    argument = Some(&rest[1..end]);
                    rest = &rest[end + 1..];
                } else {
                    out.extend_from_slice(b"%{");
                    rest = &rest[1..];
                    column += 2;
                    continue;
                }
            }
            let Some((&ch, tail)) = rest.split_first() else {
                break;
            };
            rest = tail;
            let formatted = match ch {
                b'u' => self.number.get().to_string().into_bytes(),
                b's' => {
                    if writing {
                        b"write".to_vec()
                    } else {
                        b"read".to_vec()
                    }
                }
                b'd' => format!("{:.0}", self.started.elapsed().as_secs_f64()).into_bytes(),
                b'T' => {
                    let args = argument.map(String::from_utf8_lossy);
                    self.totals
                        .checkpoint(self.started, args.as_deref())
                        .into_bytes()
                }
                b't' => localtime(argument.unwrap_or(b"%c"))?,
                b'*' => {
                    let stop = argument
                        .map(|bytes| String::from_utf8_lossy(bytes).parse::<usize>().unwrap_or(0))
                        .unwrap_or_else(width);
                    let spaces = stop.saturating_sub(column);
                    // Width is supplied by the user, not by archive data.
                    out.try_reserve(spaces)?;
                    out.resize(out.len() + spaces, b' ');
                    column += spaces;
                    continue;
                }
                b'c' => self.expand(
                    b"%{%Y-%m-%d %H:%M:%S}t: %ds, %{read,wrote}T%*\r",
                    column,
                    writing,
                )?,
                _ => vec![b'%', ch],
            };
            column = formatted
                .iter()
                .rposition(|&b| b == b'\r')
                .map_or(column + formatted.len(), |pos| formatted.len() - pos - 1);
            out.extend_from_slice(&formatted);
        }
        Ok(out)
    }

    pub fn writer<'b>(&'b self, inner: &'b mut dyn Write) -> RecordWriter<'b, 'a> {
        self.writer_after_prefix(inner, 0)
    }

    pub fn writer_after_prefix<'b>(
        &'b self,
        inner: &'b mut dyn Write,
        prefix: usize,
    ) -> RecordWriter<'b, 'a> {
        debug_assert!(prefix < self.size);
        RecordWriter {
            run: self,
            inner,
            filled: Vec::new(),
            prefix,
        }
    }

    pub fn reader<'b>(
        &'b self,
        inner: &'b mut dyn xc_core::tarball::input::Input,
    ) -> RecordReader<'b, 'a> {
        RecordReader {
            run: self,
            inner,
            record: Vec::new(),
            next: 0,
            eof: false,
        }
    }
}

#[derive(Clone, Copy)]
enum StatsMode {
    Read,
    Write,
    Delete,
}

struct Totals {
    mode: StatsMode,
    read: AtomicU64,
    written: AtomicU64,
    prefix: AtomicI64,
}

impl Totals {
    fn new(mode: StatsMode) -> Self {
        Self {
            mode,
            read: 0.into(),
            written: 0.into(),
            prefix: 0.into(),
        }
    }

    fn summary(&self, started: Instant) -> String {
        self.format(
            started,
            [
                "Total bytes read",
                "Total bytes written",
                "Total bytes deleted",
            ],
            '\n',
        )
    }

    fn checkpoint(&self, started: Instant, args: Option<&str>) -> String {
        let prefixes = if let Some(args) = args {
            let mut parts = args.split(',').chain(std::iter::repeat(""));
            std::array::from_fn(|_| parts.next().unwrap_or_default())
        } else {
            ["R", "W", "D"]
        };
        self.format(started, prefixes, ',')
    }

    fn format(&self, started: Instant, prefixes: [&str; 3], delimiter: char) -> String {
        let read = self.read.load(Ordering::Relaxed);
        let written = self.written.load(Ordering::Relaxed);
        match self.mode {
            StatsMode::Read => stats_line(read, started, prefixes[0]),
            StatsMode::Write => stats_line(written, started, prefixes[1]),
            StatsMode::Delete => {
                let deleted = i128::from(read)
                    - i128::from(self.prefix.load(Ordering::Relaxed))
                    - i128::from(written);
                format!(
                    "{}{delimiter}{}{delimiter}{}{deleted}",
                    stats_line(read, started, prefixes[0]),
                    stats_line(written, started, prefixes[1]),
                    prefix_label(prefixes[2]),
                )
            }
        }
    }
}

fn stats_line(bytes: u64, started: Instant, prefix: &str) -> String {
    let rate = (bytes as f64 / started.elapsed().as_secs_f64()) as u64;
    format!(
        "{}{bytes} ({}, {}/s)",
        prefix_label(prefix),
        human(bytes),
        human(rate)
    )
}

fn prefix_label(prefix: &str) -> String {
    if prefix.is_empty() {
        String::new()
    } else {
        format!("{prefix}: ")
    }
}

fn width() -> usize {
    std::env::var("COLUMNS")
        .ok()
        .and_then(|value| value.parse::<usize>().ok())
        .filter(|&value| value > 0)
        .unwrap_or(80)
}

fn human(n: u64) -> String {
    let units = ["B", "KiB", "MiB", "GiB", "TiB", "PiB", "EiB"];
    let mut value = n as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < units.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit > 0 && value < 10.0 {
        format!("{:.1}{}", (value * 10.0).ceil() / 10.0, units[unit])
    } else {
        format!("{:.0}{}", value.ceil(), units[unit])
    }
}

fn localtime(format: &[u8]) -> Result<Vec<u8>> {
    let format = CString::new(format)?;
    let mut buf = [0; 4096];
    // SAFETY: All time data and the output storage are local to this call.
    unsafe {
        let now = libc::time(ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        ensure!(
            !libc::localtime_r(&now, &mut tm).is_null(),
            "formatting checkpoint time"
        );
        let size = libc::strftime(buf.as_mut_ptr(), buf.len(), format.as_ptr(), &tm);
        if size == 0 {
            return Ok(Vec::new());
        }
        Ok(CStr::from_ptr(buf.as_ptr()).to_bytes().to_vec())
    }
}

pub(super) struct RecordWriter<'a, 'run> {
    run: &'a Run<'run>,
    inner: &'a mut dyn Write,
    filled: Vec<u8>,
    prefix: usize,
}

impl RecordWriter<'_, '_> {
    fn send(&mut self) -> io::Result<()> {
        if self.filled.is_empty() {
            return Ok(());
        }
        self.run.before_record(true)?;
        self.inner.write_all(&self.filled)?;
        self.run
            .committed(true, (self.prefix + self.filled.len()) as u64);
        self.prefix = 0;
        self.filled.clear();
        Ok(())
    }
}

impl Write for RecordWriter<'_, '_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = bytes
            .len()
            .min(self.run.size - self.prefix - self.filled.len());
        self.filled.try_reserve(n).map_err(io::Error::other)?;
        self.filled.extend_from_slice(&bytes[..n]);
        if self.prefix + self.filled.len() == self.run.size {
            self.send()?;
        }
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.send()?;
        self.inner.flush()
    }
}

pub(super) struct RecordReader<'a, 'run> {
    run: &'a Run<'run>,
    inner: &'a mut dyn xc_core::tarball::input::Input,
    record: Vec<u8>,
    next: usize,
    eof: bool,
}

impl Read for RecordReader<'_, '_> {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.next == self.record.len() {
            if self.eof {
                return Ok(0);
            }
            if self.run.draining.get() {
                return self.inner.read(out);
            }
            self.run.before_record(false)?;
            self.next = 0;
            self.record.clear();
            self.record
                .try_reserve(self.run.size)
                .map_err(io::Error::other)?;
            self.record.resize(self.run.size, 0);
            let mut filled = 0;
            let framed = self.inner.physical_records();
            while filled < self.record.len() {
                match self.inner.read(&mut self.record[filled..]) {
                    Ok(0) => {
                        self.eof = true;
                        break;
                    }
                    Ok(n) => {
                        filled += n;
                        if framed {
                            break;
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(error) => return Err(error),
                }
            }
            self.record.truncate(filled);
            if filled == self.run.size
                || !framed && !matches!(self.run.totals.mode, StatsMode::Delete)
            {
                self.run.committed(false, filled as u64);
            }
        }
        let n = out.len().min(self.record.len() - self.next);
        out[..n].copy_from_slice(&self.record[self.next..self.next + n]);
        self.next += n;
        Ok(n)
    }
}

impl xc_core::tarball::input::Input for RecordReader<'_, '_> {
    fn drain_after_read(&self) -> bool {
        self.inner.drain_after_read()
    }

    fn skip_records(&mut self, position: u64, remaining: u64) -> io::Result<u64> {
        let buffered = (self.record.len() - self.next) as u64;
        if self.eof || remaining <= buffered {
            return Ok(0);
        }
        let next = position
            .checked_add(buffered)
            .ok_or_else(|| io::Error::other("archive offset overflow"))?;
        let skipped = self.inner.skip_records(next, remaining - buffered)?;
        if skipped == 0 {
            return Ok(0);
        }
        // Already fetched bytes are included in the counter. GNU counts
        // sought records in totals but doesn't fire read actions for them.
        self.next = self.record.len();
        self.run.committed(false, skipped);
        Ok(buffered + skipped)
    }
}
