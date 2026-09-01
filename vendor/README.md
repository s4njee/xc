# Vendored dependencies

## `lzma-rust2`

Upstream: <https://github.com/hasenbanck/lzma-rust2>
Revision: `e7b2aa18ca9fd5670ca5f1b1859f749a8161b628` (tag `v0.20.0`)

Vendored because `xc` needs two fixes to the LZMA2 multithreaded writer that
are not upstream. `Cargo.toml`'s `[patch.crates-io]` points at this directory,
so **this directory and that patch section must always be committed together** —
committing one without the other breaks every clone at dependency resolution.

The complete delta against upstream is `lzma-rust2.patch`, kept so the fork can
be rebased onto a later release or retired entirely.

### What is changed, and why

1. **`src/work_pool.rs` — removed the `join()` in `WorkPool::drop`.**
   This is a deadlock fix. A worker that has finished a unit parks in
   `result_tx.send()` on a `sync_channel(1)`; neither the shutdown flag nor the
   closed work queue can reach it there, and `result_rx` is a field of
   `WorkPool`, so it is still alive for the whole of `drop`. Joining therefore
   hung forever whenever the pool was dropped with results outstanding — which
   is every error path. Reproduced end to end: `xc -c --format 7z --threads 8`
   writing a 400 MB member to a full volume hung indefinitely instead of
   reporting `ENOSPC`.

   This is an upstream bug, not an `xc`-specific need. Reporting it upstream is
   the path to retiring this fork.

2. **`src/enc/lzma2_writer_mt.rs` — added producer backpressure.**
   Upstream dispatches work units as fast as the producer writes, so a large
   member can queue its entire input. `max_in_flight` bounds this to two waves
   per worker, and the backpressure loop treats a pool that stops early as an
   error rather than spinning.

A third file, `tests/lzma2_mt.rs`, gains a flush-semantics test. It is in the
patch but not in this tree — see below.

### What was pruned

Only what `cargo` does not need to build the library, to keep the vendored copy
around 2 MB rather than 441 MB:

| Removed | Size | Note |
| --- | --- | --- |
| `target/` | 325 MB | Build artifacts |
| `.git/` | 38 MB | Upstream history; re-clone to rebase |
| `tests/data/` | 76 MB | Test fixtures |

`src/`, `Cargo.toml`, `examples/`, `benches/`, `assets/` and the test sources
are kept, because the manifest declares explicit `[[example]]` and `[[bench]]`
targets. The crate's own test suite will not run here without `tests/data/`;
re-clone upstream at the revision above and apply `lzma-rust2.patch` to work on
the fork itself.
