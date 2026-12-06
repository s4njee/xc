//! Many jobs run at once in one process without sharing state: each gets
//! its own progress, warnings and cancellation, and produces exactly the
//! bytes it would produce alone (backlog API-2).

use anyhow::Result;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use xc_core::Sink;
use xc_core::archive::{self, Format};
use xc_core::cancel::{self, CancelToken};
use xc_core::codec::Filter;
use xc_core::diagnostics;
use xc_core::entry::{Extractor, Restore};
use xc_core::progress::{Observer, Progress};

const JOBS: usize = 32;

fn formats() -> Vec<(Format, &'static str)> {
    let mut formats = vec![
        (Format::Tar(Filter::None), "tar"),
        (Format::Tar(Filter::Gzip), "tar.gz"),
        (Format::Tar(Filter::Bzip2), "tar.bz2"),
        (Format::Tar(Filter::Xz), "tar.xz"),
        (Format::Tar(Filter::Zstd), "tar.zst"),
    ];
    if cfg!(feature = "libarchive") {
        formats.extend([(Format::Zip, "zip"), (Format::SevenZip, "7z")]);
    }
    formats
}

fn payload(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..len)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            b"abcdefgh \n"[(state % 10) as usize]
        })
        .collect()
}

/// A tree unique to one job, returned as relative path to contents.
fn tree(root: &Path, job: usize) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    for index in 0..12 {
        let relative = PathBuf::from(format!("dir-{}/file-{index}", index % 3));
        let contents = payload(1000 + 2731 * index + 97 * job, (job * 100 + index) as u64);
        fs::create_dir_all(root.join(&relative).parent().unwrap()).unwrap();
        fs::write(root.join(&relative), &contents).unwrap();
        files.insert(relative, contents);
    }
    files
}

fn read_tree(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut files = BTreeMap::new();
    let mut pending = vec![root.to_owned()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                files.insert(
                    path.strip_prefix(root).unwrap().to_owned(),
                    fs::read(&path).unwrap(),
                );
            }
        }
    }
    files
}

#[derive(Default)]
struct Counter(AtomicU64);

impl Observer for Counter {
    fn start(&self, _total: Option<u64>) {}
    fn file(&self, _path: &Path, _size: Option<u64>) {}
    fn file_done(&self) {}
    fn input(&self, bytes: u64) {
        self.0.fetch_add(bytes, Ordering::Relaxed);
    }
    fn external_input(&self, _bytes: u64) {}
    fn output(&self, _bytes: u64) {}
    fn phase(&self, _phase: &'static str) {}
    fn external(&self, _phase: &'static str) {}
    fn finish(&self) {}
}

fn job(scratch: &Path, index: usize, format: Format, suffix: &str) -> Result<()> {
    let work = scratch.join(format!("job-{index}"));
    let source = work.join("source");
    let expected = tree(&source, index);
    let archive = work.join(format!("archive.{suffix}"));
    let counter = Arc::new(Counter::default());
    let token = CancelToken::new();

    cancel::scope(&token, || {
        diagnostics::scope(
            move |warning| panic!("job {index} got a warning: {warning:?}"),
            || {
                format.create(
                    Sink::File(&archive),
                    None,
                    [(source.clone(), PathBuf::from("."))],
                    false,
                    &Progress::new(counter.clone()),
                )
            },
        )
    })?;
    let total: usize = expected.values().map(Vec::len).sum();
    assert_eq!(
        counter.0.load(Ordering::Relaxed),
        total as u64,
        "job {index} ({suffix}) counted another job's bytes"
    );

    let mut listed = Vec::new();
    archive::visit(&archive, |entry, _| {
        listed.push(entry.path.clone());
        Ok(())
    })?;
    for path in expected.keys() {
        assert!(
            listed.iter().any(|listed| listed.ends_with(path)),
            "job {index} ({suffix}) lost {path:?}: {listed:?}"
        );
    }

    let restored = work.join("restored");
    fs::create_dir(&restored)?;
    let mut extractor = Extractor::new(&restored, false, false, 0)?;
    archive::visit(&archive, |entry, data| {
        extractor.entry_with(entry, data, Restore::default())
    })?;
    extractor.finish()?;
    assert_eq!(
        read_tree(&restored),
        expected,
        "job {index} ({suffix}) restored different bytes"
    );
    Ok(())
}

#[test]
fn thirty_two_mixed_jobs_run_concurrently_byte_for_byte() {
    let scratch = tempfile::tempdir().unwrap();
    let formats = formats();
    let barrier = Arc::new(std::sync::Barrier::new(JOBS));
    let handles: Vec<_> = (0..JOBS)
        .map(|index| {
            let (format, suffix) = formats[index % formats.len()];
            let scratch = scratch.path().to_owned();
            let barrier = barrier.clone();
            thread::spawn(move || {
                barrier.wait();
                job(&scratch, index, format, suffix)
            })
        })
        .collect();
    for (index, handle) in handles.into_iter().enumerate() {
        handle
            .join()
            .unwrap_or_else(|_| panic!("job {index} panicked"))
            .unwrap_or_else(|error| panic!("job {index} failed: {error:#}"));
    }
}
