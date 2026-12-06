//! How much memory an archive index holds per entry, and how fast a cached
//! index opens (backlog BRW-2).
//!
//! The million-entry case takes a while to build its fixture, so it is
//! ignored by default: `cargo test --release --test index_memory --
//! --ignored`.

#[path = "support/zip.rs"]
mod zip;

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::time::{Duration, Instant};
use xc_core::browse::{ArchiveIndex, IndexCache, OpenOptions};

struct Counting;

static LIVE: AtomicIsize = AtomicIsize::new(0);

// SAFETY: Defers to the system allocator, only counting bytes.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        LIVE.fetch_add(layout.size() as isize, Ordering::Relaxed);
        // SAFETY: as the caller promises for alloc.
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        LIVE.fetch_sub(layout.size() as isize, Ordering::Relaxed);
        // SAFETY: as the caller promises for dealloc.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        LIVE.fetch_add(
            new_size as isize - layout.size() as isize,
            Ordering::Relaxed,
        );
        // SAFETY: as the caller promises for realloc.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// Index a ZIP of `count` empty files, and return the index's heap bytes
/// per entry, not counting names, and how long a cached open took.
fn measure(count: usize) -> (f64, Duration) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("many.zip");
    let mut names = 0usize;
    {
        let members: Vec<_> = (0..count)
            .map(|n| {
                let name = format!("dir{:04}/file{n:07}.txt", n / 1000);
                names += name.len();
                zip::Member::file(&name, b"")
            })
            .collect();
        std::fs::write(&path, zip::build(&members, b"", b"")).unwrap();
    }
    let before = LIVE.load(Ordering::Relaxed);
    let index = ArchiveIndex::open(&path).unwrap();
    let after = LIVE.load(Ordering::Relaxed);
    assert_eq!(index.len(), count);
    let retained = (after - before) as f64;
    let per_entry = (retained - names as f64) / count as f64;
    // What the index says it holds agrees with what it allocated.
    let reported = index.memory_bytes() as f64;
    assert!(
        (reported - retained).abs() / retained < 0.05,
        "memory_bytes {reported} but {retained} allocated"
    );
    drop(index);

    let options = OpenOptions::new().cache(IndexCache::new(dir.path().join("cache")));
    assert!(
        !ArchiveIndex::open_with(&path, &options)
            .unwrap()
            .is_cached()
    );
    let started = Instant::now();
    let cached = ArchiveIndex::open_with(&path, &options).unwrap();
    let elapsed = started.elapsed();
    assert!(cached.is_cached());
    assert_eq!(cached.len(), count);
    (per_entry, elapsed)
}

#[test]
fn an_index_holds_under_200_bytes_per_entry_and_reopens_from_its_cache_quickly() {
    let (per_entry, cached) = measure(100_000);
    assert!(per_entry < 200.0, "{per_entry:.1} bytes per entry");
    assert!(
        cached < Duration::from_millis(50),
        "cached open took {cached:?}"
    );
}

#[test]
#[ignore = "builds a 100 MB fixture; run with --release --ignored"]
fn a_million_entries() {
    let (per_entry, cached) = measure(1_000_000);
    println!("1,000,000 entries: {per_entry:.1} bytes per entry, cached open {cached:?}");
    assert!(per_entry < 200.0, "{per_entry:.1} bytes per entry");
}
