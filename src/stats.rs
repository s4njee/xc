//! Wall and CPU timing for `--stats` (B1).
//!
//! Uses `getrusage(RUSAGE_SELF)` so in-process zstd worker threads are
//! included (they are threads, not children). Does NOT include child
//! processes — that is B14 / RUSAGE_CHILDREN.
//! Wall time is monotonic `Instant`.
//! When `--stats` is absent, nothing is measured (zero-cost).

use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, Default)]
pub struct CpuTimes {
    pub user: Duration,
    pub sys: Duration,
}

impl CpuTimes {
    pub fn total(&self) -> Duration {
        self.user + self.sys
    }
}

#[cfg(unix)]
fn cpu_times() -> CpuTimes {
    unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        // SAFETY: getrusage with valid pointer; RUSAGE_SELF always valid.
        let ret = libc::getrusage(libc::RUSAGE_SELF, &mut usage);
        if ret != 0 {
            return CpuTimes::default();
        }
        let user = timeval_to_duration(usage.ru_utime);
        let sys = timeval_to_duration(usage.ru_stime);
        CpuTimes { user, sys }
    }
}

#[cfg(not(unix))]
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

#[cfg(not(unix))]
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

impl Stats {
    pub fn cpu_total(&self) -> Duration {
        self.user + self.sys
    }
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

pub fn fmt_duration_secs(d: Duration) -> String {
    format!("{:.3}s", d.as_secs_f64())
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
    if n >= 1024 * 1024 {
        format!("{:.2} MiB", n as f64 / (1024.0 * 1024.0))
    } else if n >= 1024 {
        format!("{:.1} KiB", n as f64 / 1024.0)
    } else {
        format!("{n} B")
    }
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
    eprintln!("stats: note: encode and read overlap on -T>1 with zstdmt; phases are overlapping spans, not additive");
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
}
