//! Ordered, bounded worker pool for 7z block preparation.
//!
//! 7z members are compressed into independent (non-solid) blocks, so the
//! expensive half of `add_entry` — running the entry's bytes through LZMA2 —
//! can happen on a worker while the archive writer stays on one thread. Only
//! that half moves. Every policy decision (snapshot verification, link
//! handling, metadata collection, `HardLinkTracker` state) stays with the
//! caller, in walk order, so a parallel create stores the same members, with
//! the same metadata, in the same order as a serial one.
//!
//! Blocks are emitted strictly in submission order: a fast small member that
//! finishes early waits for the slow one in front of it, which is what fixes
//! the member order.
//!
//! The two paths are equivalent, not byte-identical: `prepare_block` frames a
//! block slightly differently from the writer's streaming encoder, so archive
//! sizes can differ by a few bytes per member. Both round-trip identically and
//! both are readable by `7zz`.
//!
//! # Why this cannot deadlock
//!
//! Two invariants, both load-bearing:
//!
//! 1. **Backpressure is applied to the task side only.** Results travel on an
//!    unbounded channel, so a worker can never block handing one back. A
//!    worker that cannot block while holding work is always safe to join, and
//!    joining is what makes shutdown deterministic. The natural-looking
//!    alternative — a bounded result channel — parks workers inside `send`
//!    where no shutdown flag can reach them, and any join then hangs forever.
//! 2. **Workers never hold a lock across a blocking wait.** They park on a
//!    condvar, which releases the queue mutex, so closing the queue always
//!    wakes every worker.
//!
//! Bounded memory follows from the same task-side budget: a prepared block
//! holds its whole compressed image in RAM, so dispatch is capped both by
//! item count and by the total input bytes in flight.

use crate::error::Error;
use crate::source::SourceSnapshot;
use sevenz_rust2::{
    ArchiveEntry, EncoderConfiguration, PreparedBlock, SourceReader, prepare_block,
};
use std::collections::{BTreeMap, VecDeque};
use std::io::Read;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::thread::JoinHandle;

/// Total source bytes allowed in flight before dispatch blocks, on top of the
/// item-count window. A prepared block is held in memory until it is pushed,
/// so this is the real memory knob.
const BYTE_BUDGET_PER_WORKER: u64 = 16 * 1024 * 1024;
const MIN_BYTE_BUDGET: u64 = 64 * 1024 * 1024;

/// Data for one member, owned so it can cross to a worker.
pub(crate) struct BlockJob {
    pub entry: ArchiveEntry,
    pub source: Box<dyn Read + Send + 'static>,
    /// Source bytes, used for the in-flight budget only.
    pub size_hint: u64,
    /// Re-checked after the final read so a source that changed underneath the
    /// worker fails the archive closed, exactly as the serial path's
    /// before-and-after `verify` does.
    pub verify: Option<(PathBuf, SourceSnapshot)>,
}

/// One scheduled member.
pub(crate) enum Item {
    /// Metadata-only member (a directory). Never reaches a worker.
    Empty(ArchiveEntry),
    /// A member whose bytes must be compressed.
    Block(Box<BlockJob>),
}

/// A member ready to append, in order.
pub(crate) enum Ready {
    Empty(ArchiveEntry),
    Block(Box<PreparedBlock>),
}

enum Message {
    Done {
        index: usize,
        bytes: u64,
        outcome: Box<Result<PreparedBlock, Error>>,
    },
    /// A worker unwound. Sent from a drop guard so a panicking worker can
    /// never strand the collector waiting on a result that will not arrive.
    WorkerLost,
}

struct Task {
    index: usize,
    job: Box<BlockJob>,
}

#[derive(Default)]
struct QueueState {
    tasks: VecDeque<Task>,
    closed: bool,
}

struct Queue {
    state: Mutex<QueueState>,
    ready: Condvar,
}

impl Queue {
    fn pop(&self) -> Option<Task> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            if let Some(task) = state.tasks.pop_front() {
                return Some(task);
            }
            if state.closed {
                return None;
            }
            state = self.ready.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }

    fn push(&self, task: Task) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.tasks.push_back(task);
        drop(state);
        self.ready.notify_one();
    }

    fn close(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.closed = true;
        state.tasks.clear();
        drop(state);
        self.ready.notify_all();
    }
}

/// Fires on unwind so a panicking worker reports itself instead of leaving the
/// collector blocked on a result that will never be sent.
struct WorkerSentinel {
    tx: mpsc::Sender<Message>,
    armed: bool,
}

impl Drop for WorkerSentinel {
    fn drop(&mut self) {
        if self.armed {
            let _ = self.tx.send(Message::WorkerLost);
        }
    }
}

/// Ordered, bounded pool. Submit members in archive order, append what comes
/// back in the same order.
pub(crate) struct BlockPool {
    queue: Arc<Queue>,
    results: mpsc::Receiver<Message>,
    workers: Vec<JoinHandle<()>>,
    cancelled: Arc<AtomicBool>,
    window: usize,
    byte_budget: u64,
    outstanding: usize,
    inflight_bytes: u64,
    live_workers: usize,
    next_index: usize,
    next_emit: usize,
    pending: BTreeMap<usize, Result<Ready, Error>>,
}

impl BlockPool {
    pub(crate) fn new(threads: u32, methods: Arc<Vec<EncoderConfiguration>>) -> Self {
        let workers_wanted = (threads.max(1) as usize).min(256);
        let queue = Arc::new(Queue {
            state: Mutex::new(QueueState::default()),
            ready: Condvar::new(),
        });
        let cancelled = Arc::new(AtomicBool::new(false));
        let (tx, results) = mpsc::channel();

        let mut workers = Vec::with_capacity(workers_wanted);
        for _ in 0..workers_wanted {
            let queue = Arc::clone(&queue);
            let cancelled = Arc::clone(&cancelled);
            let methods = Arc::clone(&methods);
            let tx = tx.clone();
            workers.push(std::thread::spawn(move || {
                let mut sentinel = WorkerSentinel {
                    tx: tx.clone(),
                    armed: true,
                };
                while let Some(task) = queue.pop() {
                    if cancelled.load(Ordering::Acquire) {
                        break;
                    }
                    let bytes = task.job.size_hint;
                    let outcome = run_job(*task.job, &methods);
                    // Unbounded channel: this never blocks, which is what
                    // makes the join in `shutdown` safe.
                    if tx
                        .send(Message::Done {
                            index: task.index,
                            bytes,
                            outcome: Box::new(outcome),
                        })
                        .is_err()
                    {
                        break;
                    }
                }
                sentinel.armed = false;
            }));
        }
        drop(tx);

        let byte_budget = (workers_wanted as u64 * BYTE_BUDGET_PER_WORKER).max(MIN_BYTE_BUDGET);

        Self {
            queue,
            results,
            workers,
            cancelled,
            // Two waves so a worker always has its next task queued without
            // letting the producer run arbitrarily far ahead.
            window: workers_wanted * 2,
            byte_budget,
            outstanding: 0,
            inflight_bytes: 0,
            live_workers: workers_wanted,
            next_index: 0,
            next_emit: 0,
            pending: BTreeMap::new(),
        }
    }

    /// Schedule the next member, appending any members that have become
    /// ready to `out`, in archive order.
    ///
    /// Handing results back rather than invoking a callback keeps the archive
    /// writer out of this module's borrows, and leaves `--allow-partial`
    /// handling with the caller.
    pub(crate) fn push(
        &mut self,
        item: Item,
        out: &mut Vec<Result<Ready, Error>>,
    ) -> Result<(), Error> {
        let index = self.next_index;
        self.next_index += 1;

        match item {
            Item::Empty(entry) => {
                self.pending.insert(index, Ok(Ready::Empty(entry)));
            }
            Item::Block(job) => {
                let bytes = job.size_hint;
                // Block while the pipeline is full by either measure. The
                // `outstanding > 0` guard keeps a single oversized member from
                // deadlocking against its own budget.
                while self.outstanding > 0
                    && (self.outstanding >= self.window
                        || self.inflight_bytes.saturating_add(bytes) > self.byte_budget)
                {
                    self.collect_one()?;
                }
                self.queue.push(Task { index, job });
                self.outstanding += 1;
                self.inflight_bytes = self.inflight_bytes.saturating_add(bytes);
            }
        }

        self.take_ready(out);
        Ok(())
    }

    /// Wait for every scheduled member and hand back the remainder in order.
    pub(crate) fn finish(mut self, out: &mut Vec<Result<Ready, Error>>) -> Result<(), Error> {
        let result = self.barrier(out);
        self.shutdown();
        result
    }

    /// Drain everything scheduled so far, leaving the pool empty and ordered
    /// up to date. The caller can then append a member directly — used for
    /// members too large to hold in memory as a prepared block, which stay on
    /// the streaming path.
    pub(crate) fn barrier(&mut self, out: &mut Vec<Result<Ready, Error>>) -> Result<(), Error> {
        while self.outstanding > 0 {
            self.collect_one()?;
            self.take_ready(out);
        }
        self.take_ready(out);
        Ok(())
    }

    fn collect_one(&mut self) -> Result<(), Error> {
        loop {
            match self.results.recv() {
                Ok(Message::Done {
                    index,
                    bytes,
                    outcome,
                }) => {
                    self.outstanding -= 1;
                    self.inflight_bytes = self.inflight_bytes.saturating_sub(bytes);
                    self.pending
                        .insert(index, (*outcome).map(|b| Ready::Block(Box::new(b))));
                    return Ok(());
                }
                Ok(Message::WorkerLost) => {
                    // A worker unwound. Its task's result is never coming, so
                    // stop rather than block forever.
                    self.live_workers = self.live_workers.saturating_sub(1);
                    if self.live_workers == 0 {
                        return Err(Error::io_path(
                            "7z parallel encode",
                            std::io::Error::other("all 7z compression workers stopped"),
                        ));
                    }
                }
                Err(_) => {
                    return Err(Error::io_path(
                        "7z parallel encode",
                        std::io::Error::other("7z compression workers stopped early"),
                    ));
                }
            }
        }
    }

    /// Move every member whose turn has come into `out`, in order.
    fn take_ready(&mut self, out: &mut Vec<Result<Ready, Error>>) {
        while let Some(ready) = self.pending.remove(&self.next_emit) {
            self.next_emit += 1;
            out.push(ready);
        }
    }

    /// Stop the workers and join them. Safe by construction: no worker can be
    /// blocked handing back a result, so closing the queue releases them all.
    fn shutdown(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        self.queue.close();
        for handle in self.workers.drain(..) {
            let _ = handle.join();
        }
    }
}

impl Drop for BlockPool {
    fn drop(&mut self) {
        // Covers the early-return paths, where `finish` never ran.
        self.shutdown();
    }
}

fn run_job(
    job: BlockJob,
    methods: &Arc<Vec<EncoderConfiguration>>,
) -> Result<PreparedBlock, Error> {
    let BlockJob {
        entry,
        source,
        verify,
        ..
    } = job;
    let block = prepare_block(
        Arc::clone(methods),
        vec![entry],
        vec![SourceReader::new(source)],
    )
    .map_err(|e| match &verify {
        Some((path, _)) => Error::io_path(path, std::io::Error::other(e.to_string())),
        None => Error::io_path("7z entry", std::io::Error::other(e.to_string())),
    })?;
    // A7: the source must not have changed while the worker was reading it.
    if let Some((path, snapshot)) = verify {
        snapshot.verify(&path)?;
    }
    Ok(block)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sevenz_rust2::encoder_options::Lzma2Options;
    use std::io;
    use std::time::{Duration, Instant};

    fn methods() -> Arc<Vec<EncoderConfiguration>> {
        Arc::new(vec![Lzma2Options::from_level(1).into()])
    }

    fn job(name: &str, data: Vec<u8>) -> Item {
        let size = data.len() as u64;
        Item::Block(Box::new(BlockJob {
            entry: ArchiveEntry::new_file(name),
            source: Box::new(io::Cursor::new(data)),
            size_hint: size,
            verify: None,
        }))
    }

    /// A reader that blocks for a while, so work is genuinely in flight.
    struct SlowReader {
        remaining: usize,
    }

    impl Read for SlowReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.remaining == 0 {
                return Ok(0);
            }
            std::thread::sleep(Duration::from_millis(20));
            let n = buf.len().min(self.remaining);
            buf[..n].fill(b'x');
            self.remaining -= n;
            Ok(n)
        }
    }

    struct FailingReader;

    impl Read for FailingReader {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("synthetic read failure"))
        }
    }

    /// Later members finish first when they are much smaller, so this pins the
    /// ordering guarantee rather than a scheduling accident.
    ///
    /// Blocks do not expose their entry names once prepared, so a named marker
    /// is interleaved after each one: if a fast later block overtook a slow
    /// earlier one, the markers would come back out of sequence.
    #[test]
    fn preserves_submission_order() {
        let mut pool = BlockPool::new(4, methods());
        let mut out = Vec::new();
        // Steeply descending sizes: the last block is orders of magnitude
        // quicker to compress than the first.
        for (i, size) in [2_000_000usize, 500_000, 100_000, 10_000, 100]
            .into_iter()
            .enumerate()
        {
            pool.push(job(&format!("f{i}"), vec![b'a'; size]), &mut out)
                .unwrap();
            pool.push(
                Item::Empty(ArchiveEntry::new_file(&format!("marker{i}"))),
                &mut out,
            )
            .unwrap();
        }
        pool.finish(&mut out).unwrap();

        assert_eq!(out.len(), 10, "every member is emitted exactly once");
        let markers: Vec<String> = out
            .iter()
            .filter_map(|item| match item {
                Ok(Ready::Empty(entry)) => Some(entry.name().to_string()),
                _ => None,
            })
            .collect();
        assert_eq!(
            markers,
            vec!["marker0", "marker1", "marker2", "marker3", "marker4"],
            "members must be emitted in submission order"
        );
        // Markers sit at every odd position, i.e. each block still precedes
        // its own marker.
        for (i, item) in out.iter().enumerate() {
            let is_marker = matches!(item, Ok(Ready::Empty(_)));
            assert_eq!(is_marker, i % 2 == 1, "interleaving preserved at {i}");
        }
    }

    /// Directories interleave with data members without draining the pipeline.
    #[test]
    fn empty_members_keep_their_place() {
        let mut pool = BlockPool::new(4, methods());
        let mut out = Vec::new();
        pool.push(job("a", vec![b'a'; 50_000]), &mut out).unwrap();
        pool.push(Item::Empty(ArchiveEntry::new_file("dir")), &mut out)
            .unwrap();
        pool.push(job("b", vec![b'b'; 50_000]), &mut out).unwrap();
        pool.finish(&mut out).unwrap();

        assert_eq!(out.len(), 3);
        assert!(matches!(out[1], Ok(Ready::Empty(_))), "order is preserved");
    }

    /// A failing source surfaces as that member's error, and the rest still
    /// complete, so `--allow-partial` can act on it.
    #[test]
    fn surfaces_source_errors_without_losing_other_members() {
        let mut pool = BlockPool::new(4, methods());
        let mut out = Vec::new();
        pool.push(job("ok1", vec![b'a'; 10_000]), &mut out).unwrap();
        pool.push(
            Item::Block(Box::new(BlockJob {
                entry: ArchiveEntry::new_file("bad"),
                source: Box::new(FailingReader),
                size_hint: 0,
                verify: None,
            })),
            &mut out,
        )
        .unwrap();
        pool.push(job("ok2", vec![b'b'; 10_000]), &mut out).unwrap();
        pool.finish(&mut out).unwrap();

        assert_eq!(out.len(), 3);
        assert!(out[0].is_ok());
        assert!(out[1].is_err(), "the failing member reports at its index");
        assert!(out[2].is_ok());
    }

    /// The verify hook is what replaced the `--allow-partial` gate: a source
    /// that changed while a worker was reading it must fail the member, not
    /// silently store whatever bytes arrived.
    #[test]
    fn changed_source_fails_the_member() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("moving.bin");
        std::fs::write(&path, b"original contents").unwrap();
        let snapshot = SourceSnapshot::capture(&path).unwrap();

        // Change the file after the snapshot, before the worker verifies it.
        std::fs::write(&path, b"different contents entirely").unwrap();

        let mut pool = BlockPool::new(2, methods());
        let mut out = Vec::new();
        pool.push(
            Item::Block(Box::new(BlockJob {
                entry: ArchiveEntry::new_file("moving.bin"),
                source: Box::new(io::Cursor::new(b"original contents".to_vec())),
                size_hint: 17,
                verify: Some((path.clone(), snapshot)),
            })),
            &mut out,
        )
        .unwrap();
        pool.finish(&mut out).unwrap();

        assert_eq!(out.len(), 1);
        assert!(
            out[0].is_err(),
            "a source that changed under the worker must fail closed"
        );
    }

    /// Regression: dropping the pool with work in flight must not hang.
    ///
    /// The predecessor deadlocked here — workers parked in a bounded result
    /// channel could not observe shutdown, so joining them never returned.
    /// Results now travel on an unbounded channel, so no worker can be blocked
    /// when `shutdown` joins it.
    #[test]
    fn dropping_with_work_in_flight_does_not_hang() {
        let start = Instant::now();
        {
            let mut pool = BlockPool::new(8, methods());
            let mut out = Vec::new();
            for i in 0..32 {
                pool.push(
                    Item::Block(Box::new(BlockJob {
                        entry: ArchiveEntry::new_file(&format!("slow{i}")),
                        source: Box::new(SlowReader { remaining: 200_000 }),
                        size_hint: 200_000,
                        verify: None,
                    })),
                    &mut out,
                )
                .unwrap();
            }
            // Drop mid-flight, as every error path does.
        }
        assert!(
            start.elapsed() < Duration::from_secs(60),
            "pool drop should not block on in-flight work"
        );
    }
}
