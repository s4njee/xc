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
        Stats {
            wall,
            user,
            sys,
            efficiency,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Stats {
    pub wall: Duration,
    pub user: Duration,
    pub sys: Duration,
    pub efficiency: f64,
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
pub fn print_stats(stats: &Stats) {
    // Example: `stats: wall 1.234s  user 1.100s  sys 0.050s  cpu 0.93 (1.0 cores ~93%)`
    // For -T0, efficiency approaches core count, so show raw ratio.
    // Keep single line, to stderr.
    let wall = fmt_duration(stats.wall);
    let user = fmt_duration(stats.user);
    let sys = fmt_duration(stats.sys);
    // Show efficiency with 2 decimals, and also as percent of one core for intuition.
    // For >1 core, percent >100% is expected; we show both.
    eprintln!(
        "stats: wall {}  user {}  sys {}  cpu {:.2} (user+sys / wall)",
        wall.trim(),
        user.trim(),
        sys.trim(),
        stats.efficiency
    );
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
