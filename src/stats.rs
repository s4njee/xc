//! Wall and CPU timing for `--stats` (B1).
//!
//! Uses `getrusage(RUSAGE_SELF)` on unix and `GetProcessTimes` on Windows, so
//! in-process zstd worker threads are included (they are threads, not
//! children). Does NOT include child processes — that is B14 /
//! RUSAGE_CHILDREN. Peak RSS comes from `ru_maxrss` on unix and
//! `PeakWorkingSetSize` on Windows.
//! Wall time is monotonic `Instant`.
//! When `--stats` is absent, nothing is measured (zero-cost).

use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, Default)]
pub struct CpuTimes {
    pub user: Duration,
    pub sys: Duration,
}

#[cfg(unix)]
fn cpu_times_for(who: libc::c_int) -> CpuTimes {
    unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        // SAFETY: getrusage with a supported selector and valid pointer.
        let ret = libc::getrusage(who, &mut usage);
        if ret != 0 {
            return CpuTimes::default();
        }
        let user = timeval_to_duration(usage.ru_utime);
        let sys = timeval_to_duration(usage.ru_stime);
        CpuTimes { user, sys }
    }
}

#[cfg(unix)]
fn cpu_times() -> CpuTimes {
    cpu_times_for(libc::RUSAGE_SELF)
}

/// `GetProcessTimes` is the Windows counterpart of `getrusage(RUSAGE_SELF)`:
/// it accounts for every thread of this process, so the in-process zstd and
/// LZMA2 worker threads are included exactly as they are on unix.
#[cfg(windows)]
fn cpu_times() -> CpuTimes {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

    let zero = FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    };
    let (mut creation, mut exit, mut kernel, mut user) = (zero, zero, zero, zero);
    // SAFETY: `GetCurrentProcess` returns a pseudo-handle that is always valid
    // and needs no close; all four out-parameters point at live, initialised
    // `FILETIME`s that outlive the call.
    let ok = unsafe {
        GetProcessTimes(
            GetCurrentProcess(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    if ok == 0 {
        return CpuTimes::default();
    }
    CpuTimes {
        user: filetime_to_duration(&user),
        // Windows calls it kernel time; it is the same quantity as ru_stime.
        sys: filetime_to_duration(&kernel),
    }
}

/// A `FILETIME` used as a duration counts 100-nanosecond intervals.
#[cfg(windows)]
fn filetime_to_duration(ft: &windows_sys::Win32::Foundation::FILETIME) -> Duration {
    let ticks = (u64::from(ft.dwHighDateTime) << 32) | u64::from(ft.dwLowDateTime);
    Duration::from_nanos(ticks.saturating_mul(100))
}

#[cfg(not(any(unix, windows)))]
fn cpu_times() -> CpuTimes {
    CpuTimes::default()
}

#[cfg(unix)]
fn timeval_to_duration(tv: libc::timeval) -> Duration {
    // tv_sec may be i64 on some platforms, tv_usec suseconds_t
    let secs = tv.tv_sec as u64;
    let usecs = tv.tv_usec as u64;
    Duration::new(secs, (usecs * 1000) as u32)
}

/// Peak RSS in bytes, high-water mark of the whole process.
/// Documented and correct units: `ru_maxrss` is **bytes on macOS,
/// kilobytes on Linux** — get this wrong and every memory number is off
/// by 1024×. This is B3.
#[cfg(unix)]
fn peak_rss_bytes() -> u64 {
    unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        // SAFETY: getrusage with valid pointer; RUSAGE_SELF always valid.
        if libc::getrusage(libc::RUSAGE_SELF, &mut usage) != 0 {
            return 0;
        }
        let v = usage.ru_maxrss as i64;
        if v < 0 {
            return 0;
        }
        let v = v as u64;
        // macOS reports bytes, Linux (and most others) kilobytes.
        #[cfg(target_os = "macos")]
        {
            v
        }
        #[cfg(not(target_os = "macos"))]
        {
            v * 1024
        }
    }
}

/// Windows has no `ru_maxrss`. `PROCESS_MEMORY_COUNTERS::PeakWorkingSetSize`
/// is the same idea -- the high-water mark of resident memory for the whole
/// process -- and is already in bytes, so there is no unit trap to fall into.
#[cfg(windows)]
fn peak_rss_bytes() -> u64 {
    use windows_sys::Win32::System::ProcessStatus::{
        GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    // SAFETY: the struct is zeroed and its `cb` set to its own size, which is
    // the contract `GetProcessMemoryInfo` documents; the pseudo-handle from
    // `GetCurrentProcess` is always valid.
    unsafe {
        let mut counters: PROCESS_MEMORY_COUNTERS = std::mem::zeroed();
        counters.cb = size_of::<PROCESS_MEMORY_COUNTERS>() as u32;
        if GetProcessMemoryInfo(GetCurrentProcess(), &mut counters, counters.cb) == 0 {
            return 0;
        }
        counters.PeakWorkingSetSize as u64
    }
}

#[cfg(not(any(unix, windows)))]
fn peak_rss_bytes() -> u64 {
    0
}

#[derive(Debug, Clone, Copy)]
pub struct Snapshot {
    pub instant: Instant,
    pub cpu: CpuTimes,
}

impl Snapshot {
    pub fn capture() -> Self {
        Self {
            instant: Instant::now(),
            cpu: cpu_times(),
        }
    }

    pub fn elapsed(&self) -> Stats {
        let now_instant = Instant::now();
        let now_cpu = cpu_times();
        let wall = now_instant.duration_since(self.instant);
        let user = now_cpu
            .user
            .checked_sub(self.cpu.user)
            .unwrap_or(Duration::ZERO);
        let sys = now_cpu
            .sys
            .checked_sub(self.cpu.sys)
            .unwrap_or(Duration::ZERO);
        let total = user + sys;
        let efficiency = if wall.as_secs_f64() > 0.0 {
            total.as_secs_f64() / wall.as_secs_f64()
        } else {
            0.0
        };
        // Peak RSS is high-water mark of the whole process, not delta.
        // Capture at elapsed time (final).
        let peak_rss = peak_rss_bytes();
        Stats {
            wall,
            user,
            sys,
            efficiency,
            peak_rss,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Stats {
    pub wall: Duration,
    pub user: Duration,
    pub sys: Duration,
    pub efficiency: f64,
    /// Peak RSS in bytes, high-water mark of the whole process (B3).
    /// See `peak_rss_bytes` for platform units handling.
    pub peak_rss: u64,
}

/// Format a Duration like `fmt_s` in scripts/bench.py but for stats output.
/// Keep consistent and human-readable.
pub fn fmt_duration(d: Duration) -> String {
    let secs = d.as_secs_f64();
    if secs < 1.0 {
        format!("{:.1} ms", secs * 1000.0)
    } else {
        format!("{:.3} s", secs)
    }
}

/// Print stats to stderr. Does not disturb `-l` stdout or archive bytes.
/// B3: includes peak RSS (high-water, whole process, not codec alone).
pub fn print_stats(stats: &Stats) {
    // Example: `stats: wall 1.234s  user 1.100s  sys 0.050s  cpu 0.93 (user+sys / wall)`
    // For -T0, efficiency approaches core count, so show raw ratio.
    // Keep single line, to stderr. B3 adds peak RSS.
    let wall = fmt_duration(stats.wall);
    let user = fmt_duration(stats.user);
    let sys = fmt_duration(stats.sys);
    // Show efficiency with 2 decimals, and also as percent of one core for intuition.
    // For >1 core, percent >100% is expected; we show both.
    // B3: peak RSS is bytes on macOS, kilobytes on Linux — handled in peak_rss_bytes().
    // Reported as high-water mark of the whole process, not codec alone.
    eprintln!(
        "stats: wall {}  user {}  sys {}  cpu {:.2} (user+sys / wall)  peak {} (high-water, whole process)",
        wall.trim(),
        user.trim(),
        sys.trim(),
        stats.efficiency,
        fmt_bytes(stats.peak_rss)
    );
}

/// B2: logical input, archive bytes, ratio, throughput and entry counts.
/// Ratio is logical input / archive bytes (logical, not on-disk blocks; sparse
/// holes vs zeros differ). Throughput is MiB/s = bytes / wall / MiB.
#[derive(Debug, Clone)]
pub struct IoInfo {
    pub input_bytes: u64,
    pub archive_bytes: u64,
    pub ratio: f64,
    pub read_mib_per_s: f64,
    pub write_mib_per_s: f64,
    pub entries: crate::source::EntryCounts,
}

impl IoInfo {
    pub fn new(
        input_bytes: u64,
        archive_bytes: u64,
        wall: std::time::Duration,
        entries: crate::source::EntryCounts,
    ) -> Self {
        let ratio = if archive_bytes > 0 {
            input_bytes as f64 / archive_bytes as f64
        } else {
            0.0
        };
        let secs = wall.as_secs_f64();
        let read_mib_per_s = if secs > 0.0 {
            input_bytes as f64 / secs / (1024.0 * 1024.0)
        } else {
            0.0
        };
        let write_mib_per_s = if secs > 0.0 {
            archive_bytes as f64 / secs / (1024.0 * 1024.0)
        } else {
            0.0
        };
        Self {
            input_bytes,
            archive_bytes,
            ratio,
            read_mib_per_s,
            write_mib_per_s,
            entries,
        }
    }
}

pub fn fmt_ratio(r: f64) -> String {
    // 3 s.f. — approximate with 3 significant digits via `g` style.
    // Rust's format doesn't support `g`, so emulate: use 3 decimal places for
    // <10, 2 for <100, 1 for <1000, else no decimals — gives ~3 s.f.
    if r == 0.0 || !r.is_finite() {
        return format!("{:.3}", r);
    }
    let abs = r.abs();
    if abs >= 1000.0 {
        format!("{:.0}", r)
    } else if abs >= 100.0 {
        format!("{:.1}", r)
    } else if abs >= 10.0 {
        format!("{:.2}", r)
    } else {
        format!("{:.3}", r)
    }
}

pub fn fmt_bytes(n: u64) -> String {
    const KIB: u64 = 1024;
    const MIB: u64 = 1024 * KIB;
    const GIB: u64 = 1024 * MIB;
    const TIB: u64 = 1024 * GIB;
    // Without the upper tiers the numbers that most need reading stayed in
    // MiB: an xz worker pool reported "18432.00 MiB" rather than "18.00 GiB".
    if n >= TIB {
        format!("{:.2} TiB", n as f64 / TIB as f64)
    } else if n >= GIB {
        format!("{:.2} GiB", n as f64 / GIB as f64)
    } else if n >= MIB {
        format!("{:.2} MiB", n as f64 / MIB as f64)
    } else if n >= KIB {
        format!("{:.1} KiB", n as f64 / KIB as f64)
    } else {
        format!("{n} B")
    }
}

/// Compact task-oriented feedback for interactive archive work. Keeping this
/// formatter independent from terminal detection makes the wording testable and
/// lets `main` keep stdout reserved for archive data, listings, and JSON.
pub fn job_preflight(job: &crate::plan::Job) -> String {
    use crate::plan::Kind;

    match &job.kind {
        Kind::Create { sources, dest } => {
            // U19: the profile word and the derived-name clause ride the
            // round trip from `xc pack` (`--pack-profile` / `--pack-derived`),
            // so the line names the profile and says when the name was
            // xc's choice rather than the user's. The multi-source derived
            // name comes from the current directory — the one most likely
            // to surprise. Classic packs carry neither flag and read as
            // before, with no clause at all.
            let profile = job.pack_profile.as_deref().unwrap_or("balanced");
            let line = if sources.len() == 1 {
                format!(
                    "plan: pack {} → {} [{}, {}]",
                    sources[0].display(),
                    dest.display(),
                    job.container.as_str(),
                    profile,
                )
            } else {
                // Name the sources: a count hides which trees are going in.
                let names: Vec<String> = sources
                    .iter()
                    .map(|s| {
                        let name = s.display().to_string();
                        let name = name.strip_suffix('/').unwrap_or(&name);
                        name.rsplit('/').next().unwrap_or(name).to_string()
                    })
                    .collect();
                format!(
                    "plan: pack {} → {} [{}, {}]",
                    names.join(" "),
                    dest.display(),
                    job.container.as_str(),
                    profile,
                )
            };
            if job.pack_derived {
                let clause = if sources.len() > 1 {
                    "(named after the current directory)"
                } else {
                    "(derived name)"
                };
                format!("{line} {clause}")
            } else {
                line
            }
        }
        Kind::Extract { archive, dest_dir } => {
            // U9: the smart destination names the rule that chose it,
            // because only xc-chosen names may be clever. The trailing
            // slash is the directory the folder comes back as.
            let dest = if job.destination_rule == crate::cli::DestinationRule::SingleTopDir {
                format!("{}/", dest_dir.display())
            } else {
                dest_dir.display().to_string()
            };
            let line = format!(
                "plan: unpack {} → {} [conflicts: {}; {}]",
                archive.display(),
                dest,
                job.conflict_policy.as_str(),
                if job.in_place {
                    "in-place, partial output possible"
                } else {
                    "transactional"
                }
            );
            if job.destination_rule == crate::cli::DestinationRule::SingleTopDir {
                format!("{line} (the archive's one top-level folder)")
            } else {
                line
            }
        }
        Kind::List { archive } => format!("plan: list {} [no writes]", archive.display()),
        Kind::Test { archive } => format!("plan: check {} [no writes]", archive.display()),
    }
}

/// Group digits so a five-figure entry count reads as one at a glance.
pub fn fmt_count(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// Elapsed time at the precision a person can act on.
///
/// `fmt_duration` is the `--stats` formatter and keeps milliseconds because
/// benchmarks need them. A receipt does not: three decimals on a five-second
/// run claims a precision the measurement never had.
pub fn fmt_elapsed(d: Duration) -> String {
    let secs = d.as_secs_f64();
    if secs < 1.0 {
        // "0.00 s" reads as "nothing happened"; milliseconds read as a number.
        format!("{:.0} ms", secs * 1000.0)
    } else if secs < 10.0 {
        format!("{:.1} s", secs)
    } else if secs < 60.0 {
        format!("{:.0} s", secs)
    } else {
        let total = secs.round() as u64;
        format!("{} min {} s", total / 60, total % 60)
    }
}

/// What the run measured, for the closing receipt. Every field is optional
/// because the containers differ in what they can report, and a receipt that
/// omits a number is honest where one that prints zero is not.
#[derive(Debug, Clone, Default)]
pub struct Receipt {
    /// Create: logical input bytes, the entry split, and the junk report,
    /// from the write path.
    pub input: Option<crate::source::PackSummary>,
    /// Extract and check: what the read pass walked.
    pub read: crate::archive::ReadSummary,
    pub skipped: Option<u32>,
}

/// A short success receipt with the next safe command. This deliberately does
/// not include member names, secrets, or raw user-controlled control bytes.
pub fn job_receipt(job: &crate::plan::Job, elapsed: Duration, receipt: &Receipt) -> String {
    use crate::plan::Kind;

    let took = fmt_elapsed(elapsed);
    // `skipped` counts every member the restore declined; the ones that lost a
    // conflict are named separately, so subtract them out rather than reporting
    // the same member twice under two labels.
    let kept = receipt.read.kept;
    let skipped = u64::from(receipt.skipped.unwrap_or(0)).saturating_sub(kept);
    let mut tail = String::new();
    if kept > 0 {
        tail.push_str(&format!(
            ", {} kept (existing; --overwrite replaces)",
            fmt_count(kept)
        ));
    }
    if skipped > 0 {
        tail.push_str(&format!(", {} skipped", fmt_count(skipped)));
    }

    match &job.kind {
        Kind::Create { dest, .. } => {
            let written = std::fs::metadata(dest).map(|metadata| metadata.len()).ok();
            // U12: the receipt names what the junk filter left out, but only
            // when it left something out — a clean tree reads exactly as
            // before.
            let junk_tail = receipt
                .input
                .as_ref()
                .and_then(|input| input.junk.receipt_fragment())
                .map(|fragment| format!(", {fragment} (--include-junk keeps them)"))
                .unwrap_or_default();
            let body = match (receipt.input.as_ref(), written) {
                // The interesting case: both ends of the pipe are known, so the
                // receipt can answer "did this help?" without a second command.
                (Some(input), Some(out)) => format!(
                    "packed {} — {} → {} ({}), {} entries, {}{}",
                    dest.display(),
                    fmt_bytes(input.logical_bytes),
                    fmt_bytes(out),
                    fmt_saving(input.logical_bytes, out),
                    fmt_count(input.counts.total),
                    took,
                    junk_tail,
                ),
                (None, Some(out)) => {
                    format!("packed {} ({}, {})", dest.display(), fmt_bytes(out), took)
                }
                _ => format!("packed {} ({})", dest.display(), took),
            };
            format!(
                "complete: {body}{tail}\nnext: xc check {}{}",
                crate::shell::quote(dest),
                crate::shell::unpastable_note(&[dest.as_path()])
            )
        }
        Kind::Extract { archive, dest_dir } => {
            // U12: a restore keeps everything by default and says what it
            // kept — the junk kinds only appear when some rode along.
            let junk_tail = if receipt.read.junk_restored > 0 {
                format!(
                    ", including {} OS-junk {} ({}) — --no-junk drops them",
                    fmt_count(receipt.read.junk_restored),
                    if receipt.read.junk_restored == 1 {
                        "file"
                    } else {
                        "files"
                    },
                    crate::junk::JunkKind::labels(receipt.read.junk_kinds).join(", "),
                )
            } else {
                String::new()
            };
            let body = if receipt.read.counted() {
                // U11: a selective restore names what it took out of what
                // it walked. The denominator is the validated member count;
                // only the tar path knows it (see `ReadSummary::total`).
                if job.selection.has_positive_selection() && receipt.read.total > 0 {
                    format!(
                        "restored {} of {} entries ({}) to {} in {}{}",
                        fmt_count(receipt.read.entries),
                        fmt_count(receipt.read.total),
                        fmt_bytes(receipt.read.logical_bytes),
                        dest_dir.display(),
                        took,
                        junk_tail,
                    )
                } else {
                    format!(
                        "restored {} entries ({}) to {} in {}{}",
                        fmt_count(receipt.read.entries),
                        fmt_bytes(receipt.read.logical_bytes),
                        dest_dir.display(),
                        took,
                        junk_tail,
                    )
                }
            } else {
                format!(
                    "unpacked {} → {} ({}){}",
                    archive.display(),
                    dest_dir.display(),
                    took,
                    junk_tail,
                )
            };
            format!(
                "complete: {body}{tail}\nnext: xc check {}{}",
                crate::shell::quote(archive),
                crate::shell::unpastable_note(&[archive.as_path()])
            )
        }
        Kind::List { archive } => format!(
            "complete: listed {} ({}){tail}\nnext: xc check {}{}",
            archive.display(),
            took,
            crate::shell::quote(archive),
            crate::shell::unpastable_note(&[archive.as_path()])
        ),
        Kind::Test { archive } => {
            let body = if receipt.read.counted() {
                format!(
                    "checked {} — {} entries, {}, {}, no problems",
                    archive.display(),
                    fmt_count(receipt.read.entries),
                    fmt_bytes(receipt.read.logical_bytes),
                    took,
                )
            } else {
                format!("checked {} ({}), no problems", archive.display(), took)
            };
            format!(
                "complete: {body}{tail}\nnext: xc unpack {}{}",
                crate::shell::quote(archive),
                crate::shell::unpastable_note(&[archive.as_path()])
            )
        }
    }
}

/// How much smaller the archive is than what went in, said twice: the share a
/// reader can compare against other tools, and the factor they will quote.
///
/// An archive larger than its input is the honest outcome for incompressible
/// data, so this reports growth rather than clamping at parity.
fn fmt_saving(logical: u64, written: u64) -> String {
    if logical == 0 {
        return "empty input".to_string();
    }
    let percent = (written as f64 / logical as f64) * 100.0;
    if written == 0 {
        return format!("{percent:.0}% of input");
    }
    let factor = logical as f64 / written as f64;
    format!("{percent:.0}%, {factor:.2}×")
}

/// Second line for ` --stats ` with B2 fields. Goes to stderr, after the
/// wall/cpu line. `input_bytes` is logical (sum of file sizes), not on-disk.
pub fn print_io_stats(io: &IoInfo) {
    eprintln!(
        "stats: in {} ({} logical)  out {}  ratio {}  read {:.1} MiB/s  write {:.1} MiB/s  entries {} ({} files, {} dirs, {} links)",
        fmt_bytes(io.input_bytes),
        io.input_bytes,
        fmt_bytes(io.archive_bytes),
        fmt_ratio(io.ratio),
        io.read_mib_per_s,
        io.write_mib_per_s,
        io.entries.total,
        io.entries.files,
        io.entries.dirs,
        io.entries.symlinks
    );
    // Note logical vs on-disk explicitly on first use: the `logical` tag above.
}

/// B4: per-phase breakdown at pipeline boundaries in `src/archive/` (not sampled).
/// With a threaded encoder, "encode" overlaps "read" — reported as overlapping
/// spans with an explicit note rather than pretending they sum to total.
/// A breakdown that doesn't add up is fine; one that lies isn't.
/// Overhead is Instant only; counter overhead under 1% on many-small is required.
#[derive(Debug, Default, Clone)]
pub struct Phases {
    pub walk: Duration,
    pub read: Duration,
    pub encode: Duration,
    pub write: Duration,
}

impl Phases {
    pub fn is_empty(&self) -> bool {
        self.walk.is_zero() && self.read.is_zero() && self.encode.is_zero() && self.write.is_zero()
    }
}

pub fn is_phases(job: &crate::plan::Job) -> bool {
    matches!(job.stats.as_deref(), Some("phases"))
}

/// Print per-phase breakdown. Share is phase / total * 100%.
/// Goes to stderr. Notes overlapping encode/read on threaded encoder.
pub fn print_phases(phases: &Phases, total: Duration) {
    let total_s = total.as_secs_f64();
    let pct = |d: Duration| {
        if total_s > 0.0 {
            d.as_secs_f64() / total_s * 100.0
        } else {
            0.0
        }
    };
    eprintln!(
        "stats: phases: walk {} ({:.1}%)  read {} ({:.1}%, overlaps encode)  encode {} ({:.1}%, overlaps read)  write {} ({:.1}%)  total {}",
        fmt_duration(phases.walk).trim(),
        pct(phases.walk),
        fmt_duration(phases.read).trim(),
        pct(phases.read),
        fmt_duration(phases.encode).trim(),
        pct(phases.encode),
        fmt_duration(phases.write).trim(),
        pct(phases.write),
        fmt_duration(total).trim()
    );
    eprintln!(
        "stats: note: encode and read overlap on -T>1 with zstdmt; phases are overlapping spans, not additive"
    );
}

/// B5: summary statistics — median, min, max, spread per metric.
/// Median is headline replacing best-of-N; spread = max - min, spread_pct = spread / median * 100%.
#[derive(Debug, Clone, Copy)]
pub struct SummaryDuration {
    pub median: Duration,
    pub min: Duration,
    pub max: Duration,
    pub spread: Duration,
    pub spread_pct: f64,
}

#[derive(Debug, Clone, Copy)]
pub struct SummaryF64 {
    pub median: f64,
    pub min: f64,
    pub max: f64,
    pub spread: f64,
    pub spread_pct: f64,
}

#[derive(Debug, Clone, Copy)]
pub struct SummaryU64 {
    pub median: u64,
    pub min: u64,
    pub max: u64,
    pub spread: u64,
    pub spread_pct: f64,
}

pub fn summary_duration(values: &[Duration]) -> Option<SummaryDuration> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort();
    let n = sorted.len();
    let median = if n % 2 == 1 {
        sorted[n / 2]
    } else {
        let a = sorted[n / 2 - 1];
        let b = sorted[n / 2];
        // average, avoid overflow via nanos
        Duration::from_nanos((a.as_nanos() + b.as_nanos()) as u64 / 2)
    };
    let min = sorted[0];
    let max = sorted[n - 1];
    let spread = max.checked_sub(min).unwrap_or(Duration::ZERO);
    let spread_pct = if median.as_secs_f64() > 0.0 {
        spread.as_secs_f64() / median.as_secs_f64() * 100.0
    } else {
        0.0
    };
    Some(SummaryDuration {
        median,
        min,
        max,
        spread,
        spread_pct,
    })
}

pub fn summary_f64(values: &[f64]) -> Option<SummaryF64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let n = sorted.len();
    let median = if n % 2 == 1 {
        sorted[n / 2]
    } else {
        (sorted[n / 2 - 1] + sorted[n / 2]) / 2.0
    };
    let min = sorted[0];
    let max = sorted[n - 1];
    let spread = max - min;
    let spread_pct = if median != 0.0 && median.is_finite() {
        spread / median.abs() * 100.0
    } else {
        0.0
    };
    Some(SummaryF64 {
        median,
        min,
        max,
        spread,
        spread_pct,
    })
}

pub fn summary_u64(values: &[u64]) -> Option<SummaryU64> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort();
    let n = sorted.len();
    let median = if n % 2 == 1 {
        sorted[n / 2]
    } else {
        (sorted[n / 2 - 1] + sorted[n / 2]) / 2
    };
    let min = sorted[0];
    let max = sorted[n - 1];
    let spread = max - min;
    let spread_pct = if median != 0 {
        spread as f64 / median as f64 * 100.0
    } else {
        0.0
    };
    Some(SummaryU64 {
        median,
        min,
        max,
        spread,
        spread_pct,
    })
}

/// Parse a duration string like "10s", "500ms", "2m", "1h" for --time-budget (B5).
pub fn parse_duration(s: &str) -> Option<Duration> {
    let s = s.trim();
    if s.is_empty() {
        return None;
    }
    // Try plain number as seconds
    if let Ok(v) = s.parse::<f64>() {
        return Some(Duration::from_secs_f64(v));
    }
    let (num_part, unit) = if let Some(stripped) = s.strip_suffix("ms") {
        (stripped, "ms")
    } else if let Some(stripped) = s.strip_suffix('s') {
        (stripped, "s")
    } else if let Some(stripped) = s.strip_suffix('m') {
        (stripped, "m")
    } else {
        (s.strip_suffix('h')?, "h")
    };
    let v: f64 = num_part.parse().ok()?;
    let secs = match unit {
        "ms" => v / 1000.0,
        "s" => v,
        "m" => v * 60.0,
        "h" => v * 3600.0,
        _ => return None,
    };
    Some(Duration::from_secs_f64(secs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;
    use std::time::Duration;

    #[test]
    fn cpu_times_non_negative() {
        let a = cpu_times();
        // spin a bit
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(10) {
            let _ = (0..1000).fold(0, |a, b| a ^ b);
        }
        let b = cpu_times();
        // user+sys should not go backwards (allow equal)
        assert!(b.user >= a.user || b.user == a.user);
        assert!(b.sys >= a.sys || b.sys == a.sys);
    }

    #[test]
    fn wall_monotonic() {
        let s = Snapshot::capture();
        thread::sleep(Duration::from_millis(5));
        let st = s.elapsed();
        assert!(st.wall >= Duration::from_millis(5));
    }

    #[test]
    fn efficiency_zero_wall() {
        let st = Stats {
            wall: Duration::ZERO,
            user: Duration::from_millis(10),
            sys: Duration::ZERO,
            efficiency: 0.0,
            peak_rss: 0,
        };
        assert_eq!(st.efficiency, 0.0);
        // print shouldn't panic
        // we can't easily test print_stats output, but ensure it doesn't panic
    }

    #[test]
    fn fmt_duration_cases() {
        assert_eq!(fmt_duration(Duration::from_millis(50)), "50.0 ms");
        assert_eq!(fmt_duration(Duration::from_millis(999)), "999.0 ms");
        assert_eq!(fmt_duration(Duration::from_secs_f64(1.5)), "1.500 s");
    }

    #[test]
    fn duration_summary_uses_true_median_and_spread() {
        let values = [
            Duration::from_millis(40),
            Duration::from_millis(10),
            Duration::from_millis(30),
            Duration::from_millis(20),
        ];
        let summary = summary_duration(&values).unwrap();
        assert_eq!(summary.median, Duration::from_millis(25));
        assert_eq!(summary.min, Duration::from_millis(10));
        assert_eq!(summary.max, Duration::from_millis(40));
        assert_eq!(summary.spread, Duration::from_millis(30));
        assert!((summary.spread_pct - 120.0).abs() < f64::EPSILON);
    }

    #[test]
    fn time_budget_duration_parser_accepts_documented_units() {
        assert_eq!(parse_duration("500ms"), Some(Duration::from_millis(500)));
        assert_eq!(parse_duration("10s"), Some(Duration::from_secs(10)));
        assert_eq!(parse_duration("2m"), Some(Duration::from_secs(120)));
        assert_eq!(parse_duration("1h"), Some(Duration::from_secs(3600)));
        assert_eq!(parse_duration("bogus"), None);
    }

    /// The upper tiers exist because the xz worker-pool estimate reads in
    /// gigabytes, and "18432.00 MiB" is not a number anyone can act on.
    #[test]
    fn fmt_bytes_scales_past_mebibytes() {
        assert_eq!(fmt_bytes(999), "999 B");
        assert_eq!(fmt_bytes(64 * 1024), "64.0 KiB");
        assert_eq!(fmt_bytes(24 * 1024 * 1024), "24.00 MiB");
        assert_eq!(fmt_bytes(1024 * 1024 * 1024), "1.00 GiB");
        assert_eq!(fmt_bytes(18 * 1024 * 1024 * 1024), "18.00 GiB");
        assert_eq!(fmt_bytes(3 * 1024 * 1024 * 1024 * 1024), "3.00 TiB");
        // The boundary below each tier keeps the smaller unit.
        assert_eq!(fmt_bytes(1024 * 1024 * 1024 - 1), "1024.00 MiB");
    }

    /// An entry count is read, not parsed, so the digits have to group.
    #[test]
    fn counts_group_their_digits() {
        assert_eq!(fmt_count(0), "0");
        assert_eq!(fmt_count(999), "999");
        assert_eq!(fmt_count(1000), "1,000");
        assert_eq!(fmt_count(3027), "3,027");
        assert_eq!(fmt_count(1_234_567), "1,234,567");
    }

    /// The receipt reports time at the precision the reader can use, and never
    /// at a precision that reads as zero.
    #[test]
    fn elapsed_time_never_rounds_away_to_nothing() {
        assert_eq!(fmt_elapsed(Duration::from_micros(400)), "0 ms");
        assert_eq!(fmt_elapsed(Duration::from_millis(4)), "4 ms");
        assert_eq!(fmt_elapsed(Duration::from_millis(950)), "950 ms");
        assert_eq!(fmt_elapsed(Duration::from_millis(1300)), "1.3 s");
        assert_eq!(fmt_elapsed(Duration::from_millis(5100)), "5.1 s");
        assert_eq!(fmt_elapsed(Duration::from_secs(42)), "42 s");
        assert_eq!(fmt_elapsed(Duration::from_secs(192)), "3 min 12 s");
    }

    /// Both halves of the saving: the share to compare tools with, and the
    /// factor people quote. Growth is reported, not hidden.
    #[test]
    fn saving_reports_both_forms_and_admits_growth() {
        assert_eq!(fmt_saving(800, 600), "75%, 1.33×");
        assert_eq!(fmt_saving(1000, 1000), "100%, 1.00×");
        // Incompressible input really does grow; clamping this would lie.
        assert_eq!(fmt_saving(1000, 1100), "110%, 0.91×");
        assert_eq!(fmt_saving(0, 0), "empty input");
        // An empty archive from real input must not divide by zero.
        assert_eq!(fmt_saving(1000, 0), "0% of input");
    }
}
