# Vendored dependencies

## `lzma-rust2`

Upstream: <https://github.com/hasenbanck/lzma-rust2>
Vendored version: **0.20.1** (crates.io release)

Vendored for exactly one reason: **producer backpressure in the LZMA2
multithreaded writer**, which upstream does not have. `Cargo.toml`'s
`[patch.crates-io]` points at this directory, so **this directory and that
patch section must always be committed together** — committing one without the
other breaks every clone at dependency resolution.

`lzma-rust2.patch` is the complete delta against 0.20.1, so the fork can be
rebased onto a later release or retired.

### The one change

`src/work_pool.rs` gains `in_flight()` and `wait_for_result()`;
`src/enc/lzma2_writer_mt.rs` uses them to bound how far the producer may run
ahead of the workers. Upstream dispatches work units as fast as the caller
writes, so a single large archive member queues its entire input.

Measured on a 400 MB 7z member at `--threads 8`:

| build | peak RSS | wall |
| --- | --- | --- |
| upstream 0.20.1 | 755 MB | 15.6s |
| with backpressure | **407 MB** | 16.8s |

Peak memory without it runs to roughly 1.9x the member size, so a multi-gigabyte
member needs multi-gigabyte RAM. The cost is about 7% wall time.

### A correction, recorded on purpose

An earlier version of this file, and of commit `173a674`, claimed the fork also
carried a fix for an **upstream deadlock** in `WorkPool::drop`. **That was
wrong.** Upstream has never joined its workers in `drop` — 0.20.0 and 0.20.1
both carry the comment "JoinHandles will be dropped, which is fine since we set
the shutdown flag". The deadlocking `join()` was introduced by an earlier local
patch, not inherited; removing it restored upstream's own behaviour. There is
no upstream bug to report.

The backpressure change is **not** being proposed upstream, and this fork is
expected to be permanent. On each `lzma-rust2` release, re-apply
`lzma-rust2.patch` and re-check peak memory with the 400 MB case above; the two
patched files have been byte-identical across releases so far, so the rebase has
been mechanical.

`work_pool.rs` keeps a comment above `Drop` explaining why a join must not be
re-added, since that mistake has already been made once and cost a hang on
`ENOSPC`.

### What was pruned

Only what `cargo` does not need to build the library, keeping the vendored copy
at ~1.7 MB rather than 441 MB: `target/`, the upstream `.git/`, and
`tests/data/` fixtures. `src/`, `Cargo.toml`, `examples/`, `benches/` and
`assets/` are kept, because the manifest declares explicit `[[example]]` and
`[[bench]]` targets. To work on the fork itself, clone upstream at 0.20.1 and
apply `lzma-rust2.patch`.
