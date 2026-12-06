//! Cancellation stops a job within 250 ms in every format and phase, reports
//! a cancellation rather than a failure, and publishes no partial archive.

use anyhow::Result;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use xc_core::Sink;
use xc_core::archive::{self, Format};
use xc_core::cancel::{self, CancelToken};
use xc_core::codec::Filter;
use xc_core::entry::{Extractor, Restore};
use xc_core::progress::{Event, Observer, Progress};

const BUDGET: Duration = Duration::from_millis(250);

fn formats() -> Vec<Format> {
    let mut formats = vec![
        Format::Tar(Filter::None),
        Format::Tar(Filter::Gzip),
        Format::Tar(Filter::Bzip2),
        Format::Tar(Filter::Xz),
        Format::Tar(Filter::Zstd),
    ];
    if cfg!(feature = "libarchive") {
        formats.extend([Format::Zip, Format::SevenZip]);
    }
    formats
}

fn suffix(format: Format) -> &'static str {
    match format {
        Format::Tar(Filter::None) => "tar",
        Format::Tar(Filter::Gzip) => "tar.gz",
        Format::Tar(Filter::Bzip2) => "tar.bz2",
        Format::Tar(Filter::Xz) => "tar.xz",
        Format::Tar(Filter::Zstd) => "tar.zst",
        Format::Zip => "zip",
        Format::SevenZip => "7z",
        other => panic!("no test suffix for {other:?}"),
    }
}

/// Bytes that compress about as well as source code: a skewed alphabet from
/// a fixed pseudo-random sequence.
fn payload(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
    (0..len)
        .map(|_| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            b"etaoinshrdlucmfw\n "[((state >> 33) % 18) as usize]
        })
        .collect()
}

fn source_tree(root: &Path) -> Vec<(PathBuf, PathBuf)> {
    let tree = root.join("tree");
    fs::create_dir_all(tree.join("small")).unwrap();
    for (index, size) in [768 << 10, 512 << 10, 256 << 10].into_iter().enumerate() {
        fs::write(
            tree.join(format!("large-{index}")),
            payload(size, index as u64),
        )
        .unwrap();
    }
    for index in 0..40 {
        fs::write(
            tree.join("small").join(format!("{index}.txt")),
            payload(4096, 100 + index),
        )
        .unwrap();
    }
    vec![(tree, PathBuf::from("tree"))]
}

/// What the observer saw, so the test can cancel at the same point again.
#[derive(Clone, Debug, PartialEq)]
enum Point {
    Start,
    File(usize),
    FileDone(usize),
    Bytes(usize),
    Phase(&'static str),
    Finish,
}

/// Records each callback as a `Point` and cancels the job at one of them.
struct Trigger {
    seen: Mutex<Vec<Point>>,
    reads: AtomicUsize,
    at: Option<Point>,
    token: CancelToken,
    cancelled_at: Mutex<Option<Instant>>,
}

impl Trigger {
    fn hit(&self, point: Point) {
        let mut cancelled_at = self.cancelled_at.lock().unwrap();
        if self.at.as_ref() == Some(&point) && cancelled_at.is_none() {
            self.token.cancel();
            *cancelled_at = Some(Instant::now());
        }
        self.seen.lock().unwrap().push(point);
    }

    fn cancelled_at(&self) -> Option<Instant> {
        *self.cancelled_at.lock().unwrap()
    }
}

impl Observer for Trigger {
    fn event(&self, event: Event) {
        match event {
            Event::Totals { .. } => self.hit(Point::Start),
            Event::EntryStarted { id, .. } => self.hit(Point::File(id as usize)),
            Event::EntryFinished { id, .. } => self.hit(Point::FileDone(id as usize)),
            Event::Bytes { .. } => {
                let reads = self.reads.fetch_add(1, Ordering::Relaxed) + 1;
                // Sample long reads rather than recording every buffer.
                if reads % 64 == 0 {
                    self.hit(Point::Bytes(reads));
                }
            }
            Event::Phase(phase) => self.hit(Point::Phase(phase.label())),
            Event::Finished(_) => self.hit(Point::Finish),
            _ => {}
        }
    }
}

fn create(
    format: Format,
    roots: &[(PathBuf, PathBuf)],
    destination: &Path,
    at: Option<Point>,
) -> (Result<()>, Arc<Trigger>) {
    let token = CancelToken::new();
    let trigger = Arc::new(Trigger {
        seen: Mutex::default(),
        reads: AtomicUsize::new(0),
        at,
        token: token.clone(),
        cancelled_at: Mutex::new(None),
    });
    let progress = Progress::new(trigger.clone());
    let result = cancel::scope(&token, || {
        format.create(
            Sink::File(destination),
            None,
            roots.iter().cloned(),
            true,
            &progress,
        )
    });
    (result, trigger)
}

/// Where to cancel: the start, every phase, and the first, middle and last
/// file and byte sample. `Finish` comes after publication, so it is left out.
fn representative(seen: &[Point]) -> Vec<Point> {
    let pick = |matches: fn(&Point) -> bool| {
        let all: Vec<&Point> = seen.iter().filter(|point| matches(point)).collect();
        let mut picked: Vec<Point> = [all.first(), all.get(all.len() / 2), all.last()]
            .into_iter()
            .flatten()
            .map(|point| (*point).clone())
            .collect();
        picked.dedup();
        picked
    };
    let mut points = vec![Point::Start];
    points.extend(pick(|point| matches!(point, Point::File(_))));
    points.extend(pick(|point| matches!(point, Point::FileDone(_))));
    points.extend(pick(|point| matches!(point, Point::Bytes(_))));
    for point in seen {
        if matches!(point, Point::Phase(_)) && !points.contains(point) {
            points.push(point.clone());
        }
    }
    points.retain(|point| seen.contains(point));
    points
}

#[test]
fn create_stops_within_budget_in_every_phase_and_keeps_the_old_archive() {
    let scratch = tempfile::tempdir().unwrap();
    let roots = source_tree(scratch.path());
    let mut worst = Duration::ZERO;
    for format in formats() {
        let destination = scratch.path().join(format!("out.{}", suffix(format)));
        let (result, uncancelled) = create(format, &roots, &destination, None);
        result.unwrap();
        fs::remove_file(&destination).unwrap();

        let points = representative(&uncancelled.seen.lock().unwrap());
        assert!(points.len() >= 6, "{format:?}: {points:?}");
        for point in points {
            fs::write(&destination, b"previous archive").unwrap();
            let (result, trigger) = create(format, &roots, &destination, Some(point.clone()));
            let returned = Instant::now();
            let cancelled_at = trigger.cancelled_at().expect("trigger point reached");
            let latency = returned - cancelled_at;
            worst = worst.max(latency);
            let error = result.expect_err("a cancelled create must fail");
            assert!(
                cancel::is_cancelled(&error),
                "{format:?} at {point:?}: {error:#}"
            );
            assert!(
                latency <= BUDGET,
                "{format:?} took {latency:?} to stop after {point:?}"
            );
            assert_eq!(
                fs::read(&destination).unwrap(),
                b"previous archive",
                "{format:?} at {point:?} replaced the archive"
            );
            let leftovers: Vec<_> = fs::read_dir(scratch.path())
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .filter(|name| name.to_string_lossy().starts_with(".tmp"))
                .collect();
            assert!(leftovers.is_empty(), "{format:?}: {leftovers:?}");
        }
        fs::remove_file(&destination).unwrap();
    }
    eprintln!("worst create cancel latency: {worst:?}");
}

/// Cancel from another thread after `delay` while extracting `archive`, and
/// return how long the job took to stop, or `None` if it finished first.
fn extract_cancelled_after(
    archive: &Path,
    destination: &Path,
    delay: Duration,
) -> Option<Duration> {
    let token = CancelToken::new();
    let cancelled_at = Arc::new(Mutex::new(None));
    let canceller = thread::spawn({
        let token = token.clone();
        let cancelled_at = cancelled_at.clone();
        move || {
            thread::sleep(delay);
            *cancelled_at.lock().unwrap() = Some(Instant::now());
            token.cancel();
        }
    });
    let result: Result<()> = cancel::scope(&token, || {
        fs::create_dir_all(destination)?;
        let mut extractor = Extractor::new(destination, true, false, 0)?;
        archive::visit(archive, |entry, data| {
            extractor.entry_with(entry, data, Restore::default())
        })?;
        extractor.finish()
    });
    let returned = Instant::now();
    canceller.join().unwrap();
    match result {
        Err(error) => {
            assert!(cancel::is_cancelled(&error), "{error:#}");
            let cancelled_at = cancelled_at.lock().unwrap().expect("cancel happened");
            Some(returned - cancelled_at)
        }
        Ok(()) => None,
    }
}

#[test]
fn extract_stops_within_budget() {
    let scratch = tempfile::tempdir().unwrap();
    let roots = source_tree(scratch.path());
    let mut worst = Duration::ZERO;
    for format in formats() {
        let archive = scratch.path().join(format!("in.{}", suffix(format)));
        let (result, _) = create(format, &roots, &archive, None);
        result.unwrap();
        let mut cancelled = 0;
        for delay_ms in [0, 1, 3, 7, 15, 30, 60] {
            let destination = scratch
                .path()
                .join(format!("out-{}-{delay_ms}", suffix(format)));
            let Some(latency) =
                extract_cancelled_after(&archive, &destination, Duration::from_millis(delay_ms))
            else {
                continue;
            };
            cancelled += 1;
            worst = worst.max(latency);
            assert!(
                latency <= BUDGET,
                "{format:?} took {latency:?} to stop {delay_ms} ms into extraction"
            );
            fs::remove_dir_all(&destination).ok();
        }
        assert!(cancelled >= 2, "{format:?} finished before most cancels");
    }
    eprintln!("worst extract cancel latency: {worst:?}");
}

#[test]
fn cancelling_one_job_leaves_a_concurrent_job_running() {
    let scratch = tempfile::tempdir().unwrap();
    let roots = source_tree(scratch.path());
    let format = Format::Tar(Filter::Gzip);
    let survivor = thread::spawn({
        let roots = roots.clone();
        let destination = scratch.path().join("survivor.tar.gz");
        move || {
            let token = CancelToken::new();
            cancel::scope(&token, || {
                format.create(
                    Sink::File(&destination),
                    None,
                    roots,
                    true,
                    &Progress::default(),
                )
            })
            .map(|()| destination)
        }
    });
    let (result, _) = create(
        format,
        &roots,
        &scratch.path().join("cancelled.tar.gz"),
        Some(Point::File(1)),
    );
    assert!(cancel::is_cancelled(&result.unwrap_err()));
    let survivor = survivor.join().unwrap().unwrap();
    let mut names = Vec::new();
    archive::visit(&survivor, |entry, _| {
        names.push(entry.path.clone());
        Ok(())
    })
    .unwrap();
    assert_eq!(names.len(), 1 + 1 + 3 + 40, "{names:?}");
}

/// The backlog's large case: a 1 GB single-member xz read. Slow to set up,
/// so run it explicitly with `cargo test -p xc-core --release -- --ignored`.
#[test]
#[ignore]
fn one_gigabyte_xz_member_read_stops_within_budget() {
    let scratch = tempfile::tempdir().unwrap();
    let tree = scratch.path().join("big");
    fs::create_dir(&tree).unwrap();
    // Real data, not a sparse file, so the member's payload is 1 GiB.
    let chunk = payload(1 << 20, 7);
    let mut file = std::io::BufWriter::new(fs::File::create(tree.join("member")).unwrap());
    for _ in 0..1024 {
        std::io::Write::write_all(&mut file, &chunk).unwrap();
    }
    drop(file);
    let archive = scratch.path().join("big.tar.xz");
    // Level 0 keeps setup short; decoding cost per byte is what matters.
    Format::Tar(Filter::Xz)
        .create(
            Sink::File(&archive),
            Some(0),
            [(tree, PathBuf::from("big"))],
            true,
            &Progress::default(),
        )
        .unwrap();
    // Cancel early, midway and late in the read, whatever this machine's speed.
    let full = Instant::now();
    let whole = scratch.path().join("full");
    fs::create_dir(&whole).unwrap();
    let mut extractor = Extractor::new(&whole, true, false, 0).unwrap();
    archive::visit(&archive, |entry, data| {
        extractor.entry_with(entry, data, Restore::default())
    })
    .unwrap();
    extractor.finish().unwrap();
    let full = full.elapsed();
    fs::remove_dir_all(scratch.path().join("full")).unwrap();
    for fraction in [0.1, 0.5, 0.9] {
        let delay = full.mul_f64(fraction);
        let destination = scratch.path().join(format!("out-{fraction}"));
        let latency = extract_cancelled_after(&archive, &destination, delay)
            .unwrap_or_else(|| panic!("finished before {delay:?} of {full:?}"));
        assert!(latency <= BUDGET, "{latency:?} at {delay:?} of {full:?}");
        fs::remove_dir_all(&destination).ok();
    }
}
