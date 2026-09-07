# xc — performance and polish backlog (ship gate)

Stories that take `xc` from "feature-rich on a checkout" to **shippable**. The
product question for this backlog is:

> When someone replaces `tar | zstd` with `xc` on a real tree, do they get an
> archive they can read back, at a speed and polish level that does not make
> them regret the swap?

This is deliberately *not* a feature backlog. Feature work lives in
[backlogv2.md](backlogv2.md); benchmark-harness work lives in
[BENCHMARKS-BACKLOG.md](BENCHMARKS-BACKLOG.md). Everything here is either a
correctness/performance defect in an already-shipped code path, or a rough edge
a first-time user hits in the first ten minutes.

## Measured baseline (2026-09-01)

All figures from this working tree at `a1c45ce`, release build, macOS 25.6,
10 logical cores, APFS. Commands are reproducible as written.

Two corpora: a **bulk** corpus (1 GiB of mixed-entropy data in 4 files) and a
**real metadata-heavy** corpus (`corpora/split` — 391,845 congressional
JSON/XML files, 3.1 GiB, ~8 KB average).

| Workload | xc | system tools | Ratio |
|---|---|---|---|
| **Pack** 1 GiB bulk, level 3, `-T0` | 1.44s / 0.66 user / **1.22 sys** | 0.50s / 0.67 user / **0.66 sys** | **2.9× slower** |
| **Pack** 1 GiB bulk, default `balanced` (L11) | 1.89s, **377 MB** peak RSS | — (not level-matched) | see note |
| **Pack** 391,845 files, level 3, `-T0` | **152.4s** / 8.1 user / 100.0 sys, 131,952,369 B | 308.5s / 15.9 user / 244.0 sys, 131,822,980 B | **2.0× faster**, same size |
| **Unpack** 1 GiB bulk | ~~2.25s~~ **0.98s** (S1) | 0.95s | **parity** |
| **Unpack** 5,008 small files (synthetic) | 3.25s (3.07 sys) | 0.76s (0.67 sys) | 4.3× slower |
| **Unpack** 391,845 files | ~~372.4s~~ **340.6s** / 11.2 user / 296.0 sys (S1) | 245.1s / 13.3 user / 213.2 sys | **1.4× slower** |
| List/check/info/unpack a 9 GiB tree | ~~fails, exit 4~~ **works** (S1) | works | — |

Read this table carefully, because it does not say "xc is slow":

- **Pack on metadata-heavy trees is a win on macOS only — it reverses on
  Linux.** On this laptop xc beats `tar | zstd` by 2.0× on the 391k-file
  corpus. On `freya` (16c/32t, ext4, GNU tar) the same like-for-like comparison
  runs **3.8× the other way**: 10.97s against 2.88s. GNU tar packs 391,845
  files in 2.88s where bsdtar on APFS took 308s, so the macOS result was
  measuring the platform's small-file syscall cost and bsdtar, not an xc
  advantage. See [BENCHMARKS-FREYA.md](BENCHMARKS-FREYA.md). Treat every ratio
  in this file as platform-scoped until checked on both.
- **xc has no compression advantage.** An earlier draft of this table claimed a
  22% smaller archive. That was wrong, and the mistake is worth recording so it
  is not repeated: the comparison was not like-for-like. macOS bsdtar stores
  `com.apple.provenance` (which macOS stamps on nearly every file) as a pax
  `SCHILY.xattr` header per member, and it walks in readdir order while xc
  sorts. Correcting both — `tar --format=ustar --no-xattrs -n` over a sorted
  file list — the two archives come out within 0.1% of each other, with **xc
  marginally larger**. At the same level, on the same bytes, zstd is zstd. The
  README documents this under "Comparing archive sizes against macOS `tar`".
  Any future ratio claim must control for xattrs and entry order.
- **Pack on bulk data is the regression.** The 1 GiB corpus has only four
  files, so per-entry overhead cannot explain the gap: user time is identical
  and system time nearly doubles. That is one extra write plus one extra read
  of every byte — see S2.
- **Unpack is slower in every shape**, and is where the remaining work is — but
  trust the 391k row (**1.5×**) over the 5,008-file synthetic row (4.3×). The
  small synthetic corpus is only 148 MB and is dominated by fixed per-run costs;
  at real scale the gap narrows considerably. Size S4 against 1.5×, not 4.3×.
  In absolute terms it is still ~127s of avoidable wall time and ~100s of
  avoidable system time on a single restore (~256 µs of extra kernel time per
  file), which is worth reclaiming but is not a crisis.
- Level-3 bulk output sizes matched within 0.001% (604,588,506 vs 604,596,325
  bytes), so the level-3 rows compare identical compression work.
- The `balanced` row is **not** a fair speed comparison — `balanced` resolves to
  zstd level 11 (`xc pack --explain`), against `zstd -3`, so xc is doing far
  more compression work there. It is listed only for its **377 MB peak RSS**,
  which is worth a look on memory-constrained hosts: it is 3× the level-3
  figure and is set by zstd window size × 10 workers. If it proves to be a
  problem, cap worker count by available memory rather than by core count —
  file that as a follow-up, not as part of S2.

Across every row, **user time is at or below the system tools' — the gap is
always system time.** xc is not computing more; it is doing more I/O and more
syscalls than the work requires.

Reproduce the headline row:

```bash
/usr/bin/time -p xc pack CORPUS out.tar.zst -q --level 3 --threads 0
```

```bash
/usr/bin/time -p sh -c 'tar cf - CORPUS | zstd -3 -T0 -q -o sys.tar.zst'
```

Other baseline facts:

- Test suite: **296 pass, 1 fail** (`readme_documents_e0_shorthand_reference`)
- Build: **32 rustc dead-code warnings**, **64 clippy warnings**, 0 errors
- Binary: **7.21 MB**; with `lto="fat"`/`codegen-units=1`/`strip` it is **4.43 MB**
- Startup: ~7 ms per invocation — healthy, no action needed
- Man page and bash/zsh/fish completions already generate into `docs/generated/`

---

## E7b — Buildable and distributable

### S13 — Commit the tree that actually builds `xc` · P0 · S · Done (2026-09-02, CI unproven)

**As a** new contributor or packager
**I want** `git clone && cargo build` to produce the `xc` that exists today
**so that** the project is not one laptop away from being lost.

*Corrected 2026-09-01. An earlier draft claimed a fresh clone fails to build,
reasoning that `Cargo.toml` patches `lzma-rust2` to an untracked `vendor/` path.
That was wrong: a clean clone built fine. The patched manifest was itself
uncommitted, so `HEAD` never referenced `vendor/` at all. The hazard was latent,
not active.*

**Done.** `vendor/lzma-rust2` and the `[patch.crates-io]` section that requires
it are now committed together (`173a674`), which is what closes the latent
breakage — committing either alone breaks every clone at dependency resolution.
The vendored copy is pruned to 1.8 MB from 441 MB, with `vendor/README.md`
recording provenance (upstream `e7b2aa1`, tag `v0.20.0`) and
`vendor/lzma-rust2.patch` the exact delta. `corpora/` is now ignored
(`ccad752`); it is 62 GB in the repo root and the only rule had been `/target`.
A clean clone of the new `HEAD` builds, verified.

**Closed except for CI (2026-09-02).** The working tree is clean, all 38
source files are tracked, and a scratch `git clone` of `HEAD` builds — verified
by cloning to a temp directory and running `cargo build --release` there, not
by inspecting the index.

Acceptance:

- ~~`vendor/lzma-rust2` committed with `Cargo.toml`'s patch section~~ done
- ~~`vendor/` records upstream revision and local delta~~ done
- ~~`.gitignore` covers `corpora/`~~ done
- ~~The remaining source files are committed, so `HEAD` builds the `xc` this
  backlog describes~~ done — 38/38 tracked, clean clone builds
- ~~**CI builds from a scratch clone**, not an incremental working tree, so a
  future manifest/vendor split cannot ship silently~~ done under S10:
  `.github/workflows/ci.yml` builds and tests from an `actions/checkout` clone
  on Linux and macOS. Written and locally verified, but never executed — this
  repository has no remote, so the first push is the first real run.

### S14 — Keep the `lzma-rust2` fork minimal · P3 · S · Settled (2026-09-01)

**As a** maintainer
**I want** the vendored fork to be small, current, and obviously justified
**so that** carrying it indefinitely costs almost nothing.

*Corrected 2026-09-01. The first draft of this item — and commit `173a674`, and
`vendor/README.md` — claimed the fork carried a fix for an **upstream deadlock**
in `WorkPool::drop`, and that reporting it upstream was the route to retiring
it. **That was wrong.** Upstream has never joined its workers in `drop`; 0.20.0
and 0.20.1 both carry the comment "JoinHandles will be dropped, which is fine
since we set the shutdown flag". The deadlocking `join()` came from an earlier
local patch, not from upstream. Removing it restored upstream's own behaviour.*

**Settled: the fork is retained deliberately and will not be proposed
upstream.** Contributing AI-assisted changes to third-party projects carries
process friction this project does not want to take on. The fork is not
technical debt to be paid down; it is a small, documented, permanent dependency.

**Done.**

- Rebased 0.20.0 → **0.20.1**, picking up an upstream decoder fix the old base
  lacked (an uncompressed LZMA2 chunk is handed over as it is copied rather
  than only once the dictionary fills)
- Delta reduced to a **single feature in two files**: producer backpressure in
  the LZMA2 multithreaded writer
- Pruned to ~1.7 MB from 441 MB; `vendor/README.md` records provenance and
  `vendor/lzma-rust2.patch` the exact delta

Why it is worth keeping — 400 MB 7z member at `--threads 8`:

| build | peak RSS | wall |
| --- | --- | --- |
| upstream 0.20.1 | 755 MB | 15.6s |
| with backpressure | **407 MB** | 16.8s |

Upstream peaks at roughly 1.9× the member size, so a multi-gigabyte member wants
multi-gigabyte RAM. Bounded memory is worth ~7% wall time.

Standing maintenance, not a milestone:

- On each `lzma-rust2` release, re-apply `vendor/lzma-rust2.patch` and re-run
  the 400 MB memory check above. The patched files have been stable across
  releases so far, so this is expected to stay mechanical
- If the delta ever stops applying cleanly, the cheaper option is to bound
  memory from `xc` instead: large members already take the streaming path in
  `archive/sevenz_pool.rs`, so capping LZMA2 workers by available memory there
  would remove the patch entirely
- `work_pool.rs` keeps a comment above `Drop` explaining why a join must not be
  re-added; that mistake has already been made once and cost a hang on `ENOSPC`

---

## E8 — Archives xc can actually read back

### S1 — Remove the 8 GiB decode ceiling · P0 · L · Done (2026-09-01)

**As a** user who packed a large tree with `xc`
**I want** `xc` to list, check, and unpack the archive it just wrote
**so that** the tool is not a one-way door.

`extract_tar`, `test_tar`, `list_tar` and both `info` paths each decoded the
whole archive into a `tempfile`, then read that spool twice — once to validate,
once for real — and `copy_bounded` aborted past `MAX_TAR_VALIDATION_SPOOL`
= 8 GiB. `xc` could write archives it then refused to read.

**Fixed by collapsing the two passes into one.** Every A3 rule (name
normalization, member/path-byte limits, duplicate and portable-collision
detection, link-escape checks) is *incremental*, so `MemberValidator` applies
them member by member during the single decode pass. The safety property is
unchanged because A2 already supplies it: a staged restore writes into a
temporary tree that is discarded whole when a later member is rejected, so the
destination is never touched by a bad archive. `--member` requests are
confirmed at end of stream, still before commit.

`--here` is the exception — it writes straight into the destination, so it
still validates the archive first, by re-decoding from the path rather than
spooling. In-place from stdin cannot be re-read and is now refused with a
pointer at the staged restore, instead of silently reinstating a bounded spool.

Result on a 9 GiB tree (884 KB archive) that previously failed all four
commands with exit 4:

| command | before | after |
| --- | --- | --- |
| `list` | exit 4 | works |
| `check` | exit 4 | works |
| `info` | exit 4 | works |
| `unpack` | exit 4 | works, round-trip identical |

Peak RSS restoring it is **11.5 MB** — O(1) in archive size.

Removing the spool also removed a full write and two reads of every decoded
byte, so bulk restore got faster as a side effect:

| | before | after | system tools |
| --- | --- | --- | --- |
| Unpack 1 GiB bulk | 2.25s | **0.98s** | 0.95s |
| Unpack 391,845 files | 372.4s | **340.6s** | 245.1s |

Bulk restore reaches parity with `zstd -dc \| tar x`, from 2.0× slower. The
metadata-heavy case improves only ~9%, which localizes the rest of that gap:
it is per-member syscall work (S4), not the spool.

Acceptance:

- ~~`list`, `check`, `unpack` succeed at arbitrary decoded size~~ done, plus `info`
- ~~`list` never spools archive data; temp use O(1)~~ done — 11.5 MB peak
- ~~A3 preserved via the staging tree rather than a pre-spool~~ done;
  `zip_slip_dotdot_fails_closed` and
  `in_place_still_validates_the_full_member_plan_before_writing` still pass
  unmodified, and both assert an earlier good member is *not* materialized
- ~~No silent hard cap~~ done — the constant is deleted, not raised
- ~~Regression test round-trips a tree decoding past 8 GiB~~ done —
  `decodes_larger_than_the_old_eight_gib_ceiling`, `#[ignore]`d because it
  writes ~18 GiB; passes in 55s

### S2 — Stop spooling every source file during pack · P1 · L · Done (2026-09-01)

**As a** user packing a large tree
**I want** source bytes to reach the compressor once
**so that** packing is not gated on writing a second copy to the temp volume.

`append_entry` copied every regular file into a `tempfile` and read it back to
feed `builder.append_data`, so every packed byte was written and re-read
through the filesystem on top of being read from the source.

**The spool turned out to have a second purpose**, which is what shapes the
fix. It is not only about A7: `--allow-partial` continues after a member fails,
so a member must never be *started* unless its source can be read in full —
otherwise a mid-read failure leaves member data disagreeing with the size
already written into its header, and the archive is malformed. Reading to a
private copy first is what buys that.

Without `--allow-partial` that guarantee is free: every error aborts the whole
archive, and the archive is a temporary file committed by rename, so a torn
member can never be published. So the split is by mode, not by format:

- **default** — stream the source straight into the container, verifying the
  walk snapshot before the read and again after it
- **`--allow-partial`** — keep the spool, because partial archives must still
  be well-formed

A7 verified by experiment rather than argument: truncating a file *during its
own read* gives `xc: src/big.bin: source changed while it was being archived`,
exit 3, archive discarded. (A first attempt at this test was wrong — modifying
a file before the streaming walk reaches it is not a violation, since the
snapshot is captured as the walk arrives.)

Measured on `freya.local`, both binaries interleaved run-for-run so machine
noise hits both arms equally. **Every archive byte-identical to before.**

The durable figure is **CPU-seconds** — the work the spool actually wasted.
Reproduced exactly across two independent sessions, n=5 each:

| corpus | CPU-s before | CPU-s after | reduction |
| --- | ---:| ---:| ---:|
| `large1gb` | 0.89 | 0.65 | **−27%** |
| `split` | 12.42 | 9.05 | **−27%** |
| `models` | 3.62 | 3.52 | −3% |

Wall clock, zstd-3 `--threads 0`:

| corpus | before | after | speedup | reproducible? |
| --- | ---:| ---:| ---:| --- |
| `split` | 10.83s | **7.40s** | 1.46× | yes — 1.46× in both sessions |
| `models` | 0.74s | **0.45s** | 1.64× | yes — 1.64× and 1.78× |
| `large1gb` | — | — | — | **no — see below** |

`models` at level 11 is unchanged (4.77s → 4.75s) because that configuration is
genuinely codec-bound at 22.88 CPU: the spool was hidden behind compression work.
Its 3% CPU reduction says the same thing.

**`large1gb` wall clock is not a usable metric on this host.** It is
write-bandwidth-bound — 847 MB in, ~888 MB out — so a benchmark loop writing
that repeatedly hits writeback throttling and the number stops reflecting the
program. Eight consecutive runs of one binary gave a tight 0.34–0.38s, while an
interleaved two-binary loop over the same work gave 3.6–3.9s for both arms. Its
CPU-second reduction (−27%) is the figure that means something. An earlier
draft of this item quoted 1.85× wall for this corpus; that did not reproduce
and has been removed.

Acceptance:

- ~~Regular files stream directly from source into the container writer~~ done
- ~~A source that changes mid-read still fails closed~~ done, verified by
  experiment; the atomic temp-and-rename commit is what makes aborting sufficient
- ~~Bulk pack within 20% of `tar | zstd -3 -T0`~~ met on the quiet host: 0.37s
  against 0.42s, i.e. faster. Not restatable on `freya`, where this corpus is
  write-bandwidth-bound rather than CPU-bound (see above)
- ~~Spooling kept where it is genuinely needed~~ done — selected by mode
  (`--allow-partial`) rather than unconditionally; 7z and ZIP are untouched
- ~~A7's change-detection tests pass unmodified~~ done, full suite green

**Not closed by this:** the metadata-heavy gap. `split` still packs in 7.64s
against GNU tar's 2.93s — 2.6× — because the remaining cost is per-entry
syscalls, not the spool. That is S3. The sparse-file path also still spools
(`sparse::spool_sparse_extents`); it carries its own packed-size contract and
was left out of scope.

### S3 — One open and one stat per source entry · P1 · M · Done (2026-09-01)

**As a** user packing a tree with many files
**I want** per-file syscalls proportional to the work
**so that** metadata-heavy trees are not dominated by redundant probing.

Measured before starting, on a fixed 500-file fixture: **9.0 path syscalls per
file** — 7 `statx` and 2 `openat`. Worse than this item originally estimated.

Every one of them was found by tracing rather than by reading the code, and two
were not in the original list:

| source | cost | fix |
| --- | --- | --- |
| `stat` in `write_tar` purely to report a size | 1/file, even under `-q` | the walk snapshot already has it |
| `verify()` then `symlink_metadata()` at `append_entry` entry | 2/file | one metadata acquisition, verified against itself |
| `detect_sparse` opened the file, the read opened it again | 2 opens/file | one descriptor serves detection, read, and the A7 check |
| **`attrs::collect` `stat`ed every entry to ask `is_dir()`** | 1/file | only directories can carry a default ACL; caller passes the hint |
| **`count_entries` walked every source tree on every create** | a whole extra traversal | it feeds one line of `--dry-run` output; now computed on demand |

Result on the same fixture:

| | before | after |
| --- | ---:| ---:|
| `statx` per file | 7.0 | **2.0** |
| `openat` per file | 2.0 | **1.0** |
| total | 9.0 | **3.0** |

The two remaining `statx` are the walk itself — `walkdir` and the snapshot
capture — which is the irreducible cost of learning what a directory entry is.
`append_entry` now issues **no path-based stat at all**: it opens once and takes
metadata from `fstat` on that descriptor.

That last part is also a safety improvement, not just a saving. Verifying
against `fstat` on the descriptor the data is read through cannot be fooled by
the path being swapped between check and read, which a path-based `stat` can.
The open is `O_NOFOLLOW` on unix, so a symlink appearing where the walk saw a
regular file is refused outright rather than followed.

End to end on `freya.local`, three arms interleaved, n=5, zstd-3 `--threads 0`:

| corpus | pre-S2 | S2+S3 | GNU `tar \| zstd` |
| --- | ---:| ---:| ---:|
| `split` (391,845 files) | 11.07s | **5.70s** | 2.93s |

| corpus | wall before → after | CPU-s before → after |
| --- | --- | --- |
| `split` | 10.79 → **5.49** (1.97×) | 12.37 → **7.13** (−42%) |
| `large1gb` | 0.57 → **0.36** | 0.82 → **0.57** (−30%) |
| `models` | 0.75 → **0.45** | 3.62 → 3.84 (48 files; per-entry work is noise here) |

**The gap to GNU tar on metadata-heavy trees is now 1.9×, down from 3.8×.**

Acceptance:

- ~~One `openat`/`fstat` per entry, metadata reused~~ done — 1 `openat`, and
  `append_entry` issues no path `stat`; the descriptor serves sparse detection,
  the data read, and the A7 close-out
- ~~Progress-only metadata work is skipped when the bar is disabled~~ done —
  removed entirely, the size comes from the walk snapshot
- ~~Sparse detection runs against the already-open descriptor~~ done
- Syscall count asserted by a test — **not done**; currently measured by hand
  with `strace` on a fixed fixture. Worth wiring into the suite so a regression
  is caught, but it needs a Linux-only test path

### S22 — Trim the remaining per-entry syscalls · P1 · S · Done (2026-09-02)

**As a** user packing a tree with many files
**I want** `xc` not to issue syscalls whose answer it already has
**so that** the producer costs what the work costs.

Found by profiling `xc` against GNU `tar` on the same tree rather than by
reading code. GNU tar does the same job in **6.6 syscalls per file**; `xc` was
doing **14.3**. Two of the extras were removable outright:

- **`lseek` ×3 per file — sparse probing on files that cannot be sparse.**
  `SEEK_DATA`/`SEEK_HOLE` ran on every regular file, plus a rewind afterwards.
  But `fstat` already answers it: a file with at least as many bytes allocated
  as it is long has no holes. `sparse::is_provably_dense` checks that, and a
  dense file now costs **no `lseek` at all**. Deliberately one-directional — a
  filesystem storing a dense file in fewer blocks (transparent compression)
  falls through to the probe, which is the safe direction.
- **`fcntl` + a second `close` per file — self-inflicted, by S3.** That change
  used `try_clone()` to hand a reader to the writer while keeping the
  descriptor for the A7 check. `impl Read for &File` does the same job without
  duplicating the handle.

| per file | before | after | GNU tar |
| --- | ---:| ---:| ---:|
| total syscalls | 14.3 | **9.3** | 6.6 |
| `lseek` | 3.0 | **0** | 0 |
| `close` | 2.0 | **1.0** | 1.0 |
| `fcntl` | 1.0 | **0** | 0 |

Producer CPU on `split`: **4.78 → 4.50 CPU-s** (11.06 before S2). Against GNU
tar's 3.39 the gap is now **1.33×**, from 3.3×.

What remains, and why:

| per file | `xc` | GNU tar | |
| --- | ---:| ---:| --- |
| stat family | 4.0 | 3.0 | one more than tar |
| `read` | 2.0 | 1.0 | the tar crate's `io::copy` runs to EOF; tar reads exactly `st_size` |
| `llistxattr` | 1.0 | 0 | a feature tar was told to skip — see S23 |

### The streaming pack path never got S3's first fix (2026-09-05)

S3's first row — "`stat` in `write_tar` purely to report a size … the walk
snapshot already has it" — was applied to `write_tar` and nowhere else.
`write_tar_streaming` kept a `fs::symlink_metadata` of its own per entry, to
sort the entry into the `dirs`/`symlinks`/`files` tally and to charge its size
to `logical_bytes`. That is the **default** `pack` path: `create` branches to
`create_streaming` whenever `--manifest` is off, and `--manifest` is opt-in. So
every ordinary `xc pack` has been paying this since S3 landed, including under
`-q`, where nothing reads the tally.

Everything the call answered was already in `entry.snapshot`, captured by the
walk moments earlier from the same `lstat`: `file_type()` for the tally,
`len()` for the size, and `hard_link_id()` — `nlink` and `(dev, ino)`, kept by
the snapshot since S3 — for the check that stops a second name for one inode
being charged twice. `repeats_a_hard_link` now takes the snapshot rather than a
`Metadata`, which also collapses its two `#[cfg]` bodies into one: off unix
`hard_link_id` is already `None`.

Measured on macOS/APFS by interposing on the stat family with
`DYLD_INSERT_LIBRARIES` — there is no `strace` on this host and `dtruss` wants
SIP off. Counts are exact and repeated identically across runs.

| path stat calls | before | after | delta |
| --- | ---:| ---:| ---:|
| 529-entry fixture | 1,149 | **620** | −529 |
| 200,401 empty files | 402,011 | **201,610** | −200,401 |
| `corpora/split`, 486,899 entries | 1,258,966 | **772,067** | −486,899 |

**Exactly one `lstat` per entry, on every corpus** — the delta equals the entry
count to the unit in all three. On the metadata-only corpus that is 2.006 →
**1.006** path stats per entry; on `split`, counting `fstat` too, the whole
stat family goes 4.20 → **3.20** per entry.

**It buys no measurable time on this host**, and the entry would be dishonest
without saying so. `split` here is I/O-bound — 57.0s wall of which 25.9s is
`sys`, on a laptop SSD — and the delta disappears into that. On the 200,401-
entry metadata-only corpus, the shape that should show it, twelve ABBA-ordered
runs per arm gave **6.45 vs 6.52 CPU-s**: a paired median of −0.26s against a
±0.5s block spread, which is noise, and the first naive A/B ordering was worse
than useless because the sequence drifted from 5.8s to 11.1s over fourteen runs
regardless of arm. A warm APFS `lstat` is simply too cheap for 200k of them to
clear this machine's run-to-run variance. S3's and S22's numbers came from
`freya` under `strace`, where `statx` is both costlier and countable; this
wants re-measuring there before any time claim is attached to it. The syscall
removal stands on its own either way — it is work the process was doing for an
answer it already held.

**Verified unchanged:** archive byte-identical before and after (same
SHA-256), the 529-line member listing identical, and the receipt reporting the
same 994.6 KiB logical input — which is the hard-link accounting, since the
fixture stores one inode under two names. `cargo test --release
--no-fail-fast`: **596 passed, 0 failed, 2 ignored** across 48 suites.

### S23 — Extended attributes: opt-in for `pack`, automatic for `backup` · P1 · S · Done (2026-09-02)

**As a** user packing an ordinary tree
**I want** not to pay for a metadata feature I am not using
**so that** `pack` costs what the archive costs — while a backup stays faithful.

Asking whether a file has extended attributes costs one `llistxattr` per entry
and, on `corpora/split`, found nothing 391,845 times. Measured at **0.28 CPU-s
of the producer's 4.50, about 6%** — worth having, but not worth silently
dropping ACLs for.

**Split by intent rather than by flag default.** `xc pack` is ad-hoc archiving
and now matches GNU `tar`: extended attributes and ACLs are stored only with
`--xattrs`. `xc backup` always stores them, without being asked, because a
backup exists to be restored faithfully. The two commands mean different things,
so they get different defaults.

This also keeps `--strict-metadata` coherent: it fails when a format cannot hold
metadata **you asked to store**. Without `--xattrs` there is nothing to drop, so
nothing to fail about.

Verified on Linux:

| | `SCHILY.acl.access` | `SCHILY.xattr.user.*` |
| --- | --- | --- |
| `xc pack` (default) | absent | absent |
| `xc pack --xattrs` | stored, restores | stored, restores |
| `xc backup` (no flag) | stored | stored |

Producer CPU on `split`: **4.50 → 4.13 CPU-s**, against GNU tar's 3.39 — a
**1.22×** gap. End to end, `pack split` at zstd-3 `-T0` is **4.22s** against
`tar | zstd`'s 2.91s.

The four tests that encoded the old default now pass `--xattrs` explicitly,
which is a better statement of what they are testing.

### S4 — Cache the staging parent across committed members · P1 · M · Done (2026-09-02)

**As a** user restoring a deep tree with many files
**I want** commit to not re-walk the directory chain per member
**so that** restore cost scales with file count, not file count × depth.

Profiled first, and the profile found something S4 had not: **restore cost
28.5 syscalls per file against GNU tar's 4.2**, and the largest single item was
not the chain walk.

**`readlink` ×8 per file — a `canonicalize` on every member.**
`prepare_output_path` ended with `fs::canonicalize(parent)`, which resolves
every component of the *absolute* path — so the cost scaled with how deep the
destination sits on disk, not with the archive. On this host that was eight
`readlink` calls per file, from `/mnt` down.

It is only load-bearing when a member actually traversed a symlink: the loop
above it already validates each component and calls `ensure_inside` whenever it
resolves one. Otherwise the path is the destination plus normal components that
were each verified or created on the way down, and is inside by construction.
Now tracked with a flag and skipped when no symlink was followed. **`readlink`
went 8.0/file to 0.**

**The chain walk itself — S4 as filed.** `move_staged_leaf` reopened the
destination root and walked every path component for each member. `ParentCache`
keys the most recent parent on its exact relative path and reuses the
descriptor from that same no-follow walk, so a hit never re-resolves a path and
the safety property is unchanged. It needs no invalidation: `commit_inner`
installs every leaf before committing any directory, so nothing can move out
from under a cached descriptor while it is live.

| per file | before | after | GNU tar |
| --- | ---:| ---:| ---:|
| total syscalls | 42.5 | **28.5** | 4.2 |
| `readlink` | 8.0 | **0** | 0 |
| `openat` | 8.0 | **5.1** | 1.0 |
| `close` | 8.0 | **5.1** | 1.0 |

Interleaved A/B on `corpora/split` (391,845 files), n=3:

| | wall | CPU-s |
| --- | ---:| ---:|
| before | 32.69s | 32.01 |
| **after** | **27.55s** | **26.86** |

**16% faster, and 16% less CPU.**

Acceptance:

- ~~Most recent staging parent cached and reused~~ done
- ~~No-follow property unchanged~~ done — the cache holds descriptors from the
  validated walk, keyed on the exact relative path, never re-resolved
- ~~Symlink-escape and TOCTOU tests pass~~ done, all 22 in `tests/extract.rs`
  unmodified, including `zip_slip_dotdot_fails_closed` and the in-place variant
- **Within 15% of `zstd -dc \| tar x` — not met.** Restore is 27.55s against
  6.68s, still ~4×. See S24.

### S24 — Close the rest of the restore gap · P1 · M · Partly done (2026-09-02)

**As a** user restoring a large tree
**I want** restore to cost what the writes cost
**so that** the transactional guarantee is not paid for many times over.

Three sources of repetition, all the same shape: work correct for the *first*
member of a directory was redone for every later member of it.

- **`create_dir_all` on the staged parent, per member.** `prepare_output_path`
  already creates every intermediate directory when the path is prepared, so
  this only ever issued a `mkdir` that returned `EEXIST`. Removed.
- **`ensure_directory_relative` walked the destination chain per member**,
  issuing a `mkdirat` (`EEXIST`) and an `openat` for each component.
  `ParentCache` now remembers which parent it has already ensured.
- **`prepare_output_path` re-walked and re-`stat`ed every component per
  member.** `TreeTarget` remembers the parent it last prepared.

That last one is **restricted to staged restores**. Under `--here` the write
root *is* the destination, where the walk is a live check against paths that
changed underneath us — so there it always runs. Skipping it there would have
traded a real safety property for speed.

| per file | before S4 | after S4 | **now** | GNU tar |
| --- | ---:| ---:| ---:| ---:|
| total syscalls | 42.5 | 28.5 | **15.5** | 4.2 |
| `statx` | 7.0 | 7.0 | **3.0** | 0 |
| `openat` | 8.0 | 5.1 | **2.1** | 1.0 |
| `mkdirat`+`mkdir` | 3.0 | 3.0 | **0** | 0 |
| `readlink` | 8.0 | 0 | 0 | 0 |

Restore of `corpora/split` (391,845 files), three arms interleaved, n=3:

| | wall |
| --- | ---:|
| before S4 | 32.57s |
| **now** | **22.30s** |
| GNU `tar` | 6.88s |

**1.46× faster than before S4, 2.7× faster than where restore started.**

Acceptance:

- ~~Directory creation happens once per directory~~ done — `mkdirat`/`mkdir`
  are gone from the per-member profile entirely
- ~~The per-component walk reuses what the previous member established~~ done,
  for staged restores; `--here` deliberately still walks every member
- **Within 50% of `zstd -dc \| tar x` — not met.** 22.30s against 6.88s is
  3.2×, down from 4.7×
- ~~A2, A3 and the conflict policy unchanged~~ done — all 22 tests in
  `tests/extract.rs` pass unmodified, and both staged and `--here` restores
  round-trip identically

**Buffered the tar reader too.** The crate reads a member as three separate
calls — 512-byte header, data, padding — so an unbuffered reader turned every
member into three tiny reads where GNU tar reads the stream in 10 KiB records.
Wrapping it in `BufReader::with_capacity(job.buf_size, …)` removes them, and
finally makes `--buf-size` mean something on the restore side.

**It bought almost nothing, and that is the useful result.** Isolated A/B:

| archive | before | after |
| --- | ---:| ---:|
| `split.tar` (uncompressed) | 22.28s | 21.54s (3%) |
| `split.tar.zst` | 22.45s | 22.27s (noise) |

For a compressed archive those three reads never reached the kernel — they were
calls into the zstd decoder, which buffers already. Removing ~1.5 M syscalls
changed the wall clock by 3% at best.

**Restore is no longer syscall-bound.** It is CPU-bound, and the gap is
userspace work per member:

| restore of 391,845 files | wall | CPU | CPU per file |
| --- | ---:| ---:| ---:|
| `xc` | 22.21s | 21.46s | **54.8 µs** |
| GNU `tar` | 6.81s | 7.71s | **19.7 µs** |

Both are CPU-bound (CPU ≈ wall). Further syscall trimming will not move this;
the remaining 35 µs per member is allocation and bookkeeping — `PathBuf` joins
per member, the validator's `HashSet<PathBuf>` insert per member, the staged
entry list that grows to one record per member. **That is where a further pass
should start, not on the syscall counts below.**

> **Wrong on both counts.** Profiling put that bookkeeping at ~6% and the
> commit phase at 42%, and there were still 30 syscalls per file to remove, not
> zero. See "Where the userspace time actually goes" below.

**What is left syscall-wise**, at 12.5 per file against tar's 4.2:

| per file | `xc` | GNU tar | |
| --- | ---:| ---:| --- |
| `statx` | 3.0 | 0 | conflict-policy checks on the destination path |
| `openat`/`close` | 2.1 | 1.0 | staged write plus the `linkat` install |
| `chmod` | 1.0 | 0 | metadata applied as a separate step rather than on the open descriptor |

### How much does staging actually cost?

Worth knowing before anyone proposes trading the A2 guarantee for speed, so it
was measured rather than assumed. `--here` skips staging entirely, but it also
runs S1's pre-validation pass, so it decodes the archive twice. With `D` for
that metadata-only pass (measured as `xc list`), `E` for extract work and `S`
for staging:

```
--here  = 2D + E          staged = D + E + S          =>  S = D + (staged − --here)
```

Solved independently for two archives of the same tree:

| archive | `D` (list) | staged | `--here` | **staging cost `S`** |
| --- | ---:| ---:| ---:| ---:|
| `split.tar.zst` | 2.25s | 22.19s | 22.13s | **2.31s** |
| `split.tar` | 1.68s | 22.09s | 21.72s | **2.05s** |

The two agree, which is the check that matters: staging is a `linkat` plus an
`unlink` per member and should not depend on the codec, and it does not.

**Staging costs about 2.1 seconds of a 22-second restore — roughly 10%.**
Removing the transactional guarantee altogether would take restore to ~20s
against GNU tar's 6.6s, still 3×. **A2 is not what makes restore slow**, and
trading it away would buy little. The 54.8 µs per file of userspace work is the
target.

Part of the syscall gap is A2 and cannot go: staging a member and installing it
with `linkat` is two operations where `tar` does one, and that is what makes an
interrupted restore leave nothing behind. But on the evidence above, none of it
is worth chasing before the userspace cost is.

### Where the userspace time actually goes (2026-09-02)

The line above — that the remaining cost is "allocation and bookkeeping,
`PathBuf` joins, the validator's `HashSet<PathBuf>` insert" — was a guess, and
profiling contradicted it. **Those together were about 6% of the run. The
commit phase was 42%.**

There is no `perf` on freya and `yama/ptrace_scope=1` blocks attaching to a
sibling, so the profile came from sampling the main thread with `gdb` while the
restore ran, launched through a shim that calls `prctl(PR_SET_PTRACER_ANY)`
(`scripts/`-adjacent helpers live in the bench workspace). ~960 samples over
three runs. Crude, but a 22-second CPU-bound run does not need better
resolution to say which call site is worth opening.

Baseline, by the frame `extract_tar` called directly:

| | share |
| --- | ---:|
| `TreeTarget::commit` | **41.8%** |
| `materialize_tar_entry` | 29.5% |
| `restore_metadata` | 10.3% |
| `prepare_member` | 6.9% |
| `MemberValidator::accept` | 4.3% |
| `normalize_member` | 1.0% |
| `progress::set_message` | 0.4% |

Inside commit, the surprise was directory work: `mkdir_at` 9.4%,
`open_child_directory_no_follow` 6.0%, `ensure_directory_relative` 2.1% —
**about a sixth of the whole restore spent walking directory chains**, in a
phase that S24 had already been through.

**Why the corpus shape mattered.** `corpora/split` is 391,845 files in 95,054
directories, essentially all at depth 4 — **4.1 files per directory**. The
parent cache from S24 held exactly one entry, so it missed on roughly every
fourth member, and every miss re-walked the chain *from the root*: an `open`
plus a `mkdirat` and an `openat` per component. Then `commit_directory` ran the
same full walk for all 95,054 directories with no cache at all. A cache sized
for "consecutive members share a parent" does nothing for a tree that changes
directory every four members.

**`DirStack`.** Both trees are now held open as a stack of descriptors for the
whole commit, and a directory change costs only the components that actually
differ — normally one. The same machinery serves the staging side, so a member
is installed with `linkat`/`unlinkat` between two already-open parents instead
of making the kernel resolve two full paths.

Two further removals fell out of it:

- **The per-leaf `exists()` probe is gone.** It was a `statx` per member
  guarding against a destination appearing while the restore was staged.
  `linkat` without `AT_SYMLINK_FOLLOW` already refuses to replace, so the probe
  was redundant *and* racy; `EEXIST` now reports the same conflict, decided
  atomically by the kernel. Strictly safer, one syscall cheaper.
- **`restore_metadata` no longer stats to learn the member type.** Every caller
  already knew it from the archive header.

And the journal stopped retaining a `PathBuf` per installed leaf for a rollback
path that is almost never taken; leaves are installed in `entries` order, so a
count names them all.

**Then the bookkeeping, which was the original target.** The validator kept a
`HashSet<PathBuf>` holding exactly the same paths as the member plan's own set
— two allocations, two hashes and two 391k-entry tables per restore, for one
set of names. `normalize_member` rewrote every path to swap backslashes that
almost never exist, and built an upper-cased `String` per component to compare
against seven short literals. `portable_collision_key` ran NFC normalization
and Unicode case folding over names that are ASCII. And with
`--strip-components 0` — the default — the member name was normalized twice,
the second time on `normalize_member`'s own output.

The second normalize is skipped **only** when nothing is stripped. Stripping
produces a genuinely different name that has to be rechecked: dropping a
leading component can expose a Windows drive prefix that was inert mid-path.

Three arms, interleaved, n=5, `corpora/split` restored from `.tar.zst`. Wall
clock on this host has ZFS flush noise in it, so CPU is the number to read:

| arm | wall | CPU | CPU/file |
| --- | ---:| ---:| ---:|
| baseline | 23.57s | 21.92s | 55.9 µs |
| + commit phase | 19.55s | 18.27s | 46.6 µs |
| + bookkeeping | **19.25s** | **17.54s** | **44.8 µs** |
| GNU `tar` | 7.00s | 7.63s | 19.5 µs |

**1.25× on CPU, and the gap to GNU tar is 2.3× rather than 2.9×.** The
bookkeeping work — what this pass set out to do — accounts for 0.73 CPU-s of
the 4.4 saved. The commit phase accounted for the rest.

Syscalls per file (`strace -f -c`, whole run; this counts more than the older
S24 table, which did not follow threads, so read it against itself):

| per file | baseline | now |
| --- | ---:| ---:|
| `openat` | 6.85 | **3.21** |
| `close` | 6.85 | **3.21** |
| `statx` | 6.15 | **3.91** |
| `mkdirat` | 2.42 | **0.49** |
| `linkat` | 1.00 | 1.00 |
| **total** | **29.89** | **18.43** |

`mkdirat` at 0.49 is 2 × 95,054 — one pass in the leaf loop and one in the
directory loop, against 95,054 directories that genuinely have to be created.
That is the floor without tracking which directories the leaf loop already
made.

**Verified unchanged:** the restored tree is byte-identical to the corpus and
its 486,899 entries carry identical type, mode, size and mtime to a baseline
restore. All 22 tests in `tests/extract.rs` pass unmodified, plus new unit
tests pinning the rewritten device-name check and the collision-key fast path
against the Unicode path it skips.

**Where a next pass should start**, from the profile of the shipped code:

| | share |
| --- | ---:|
| `materialize_tar_entry` | 36.0% — the writes themselves; see S5 |
| `TreeTarget::commit` | 33.7% — of which `linkat`/`unlinkat` 13.5% is A2, `mkdir_at` 8.4% is real directory creation |
| `restore_metadata` | ~10% — `set_mtime` is 6.7%, a path-resolved `utimensat` per file |
| `prepare_output_path` | 7.9% — the same single-parent memo problem, now on the staging side |

Two of those are tractable. `restore_metadata` applies mode and mtime by path
after the file is closed; doing it on the descriptor that is still open in
`materialize_tar_entry` would drop two path resolutions per member.
`prepare_output_path` is exactly the case `DirStack` just fixed, one phase
earlier. The rest — the writes, the `linkat`, the 95k `mkdir` — is work the job
actually requires.

### The two tractable items from that profile (2026-09-02)

Both were the same shape as the commit-phase fix: a path being resolved by the
kernel that the process already had a handle on, or a chain being re-walked
that it had already walked.

**Metadata on the descriptor that is already open.** `restore_metadata` applied
mode and mtime by path *after* `materialize_tar_entry` had written and closed
the file — and `set_mtime` had to **reopen the file it had just finished
writing** to call `set_times` on it. `materialize_tar_entry` now returns that
descriptor and `restore_metadata_on` prefers it: `fchmod` and `futimens`
instead of `chmod` and `utimensat`, and the reopen is gone outright.

Ownership and extended attributes stay path-based. Neither is on by default, so
neither earns the extra surface.

**`StageStack`.** `prepare_output_path` had exactly the problem `DirStack` had
fixed one phase later: a memo of a single parent that, whenever it changed,
re-walked the staging chain from the root with a `symlink_metadata` per
component. It now carries the resolved chain forward and walks only the
components that differ.

It holds resolved *paths*, not descriptors, because the caller still needs a
path to create the member at — and the paths are not simply the root joined
with the names. A member can name a symlink as its own parent, and the walk
re-roots at the canonical target after re-checking containment.

`--here` is untouched and still walks every member in full: there the write
root is the real destination and the walk is a live check against paths that
changed underneath us.

I predicted this would remove ~0.7 `statx` per file. **It removed 2.4.** The
old memo was missing far more often than the "4.1 files per directory" model
implied — directory members reset it, and the walk also stat'd the final
component, which no branch could act on.

| per file | baseline | after commit fix | **now** |
| --- | ---:| ---:| ---:|
| `openat` | 6.85 | 3.21 | **2.21** |
| `close` | 6.85 | 3.21 | **2.21** |
| `statx` | 6.15 | 3.91 | **1.49** |
| `mkdirat` | 2.42 | 0.49 | 0.49 |
| `chmod` | 1.24 | 1.24 | **1.00 `fchmod` + 0.24** |
| `linkat` | 1.00 | 1.00 | 1.00 |
| **total** | **29.89** | **18.43** | **14.01** |

Three arms, interleaved, n=5:

| arm | wall | CPU | CPU/file |
| --- | ---:| ---:| ---:|
| baseline | 23.00s | 21.87s | 55.8 µs |
| + commit phase, bookkeeping | 18.77s | 17.55s | 44.8 µs |
| **+ these two** | **16.97s** | **15.89s** | **40.6 µs** |
| GNU `tar` | 7.00s | 7.63s | 19.5 µs |

**Cumulatively 1.36× on wall and 1.38× on CPU, with 2.13× fewer syscalls. The
gap to GNU tar is 2.4× on wall, down from 3.3×.**

**A harness bug, found by disbelieving a result.** The first run of this
measurement reported the baseline at 35.8s wall against 22.1s CPU — a
13-second gap that no other arm had. The three arms ran in fixed order every
round, so the baseline always went first, immediately after the `rm -rf` of a
391,845-file tree, and absorbed that writeback. Rotating the order per round
brought it to 23.0s wall / 21.9s CPU, in line with every other measurement of
it. CPU-seconds were right all along, which is the argument for reading them
on this host.

**Verified unchanged:** restored tree byte-identical to the corpus, all 486,899
entries matching a baseline restore on type, mode, size and mtime — mode and
mtime being exactly what moved to the descriptor.

**A contract worth knowing about, now pinned by a test.** The two halves of a
staged restore disagree about symlinked parents on purpose. The staging walk
resolves one and re-checks containment, so the member gets written; the commit
walk opens every destination component `O_NOFOLLOW` and refuses, so the restore
fails closed with `ENOTDIR` and leaves nothing behind. That is pre-existing
behaviour — the baseline binary fails identically — but nothing tested the
*contained* case, only the escaping one, so it would have been easy to
"fix" into following the link. `tests/extract.rs` now covers both halves.

**What is left**, from the profile of the shipped code:

| | share | |
| --- | ---:| --- |
| `materialize_tar_entry` | 40.2% | the writes themselves; S5 |
| `TreeTarget::commit` | 37.5% | `linkat`/`unlinkat` 12.7% is A2, `mkdir_at` 10.9% is 95k real directory creations |
| `restore_metadata_on` | 5.9% | was 10.3% |
| `prepare_member` | 4.7% | was 6.9% |

Nothing cheap is left. The remainder is the writes, the atomic install that
buys A2, and the directories the job has to create — all work the restore
actually requires. S5 is the only one of these with an untested hypothesis
behind it.

### S5 — Buffer extraction writes to the configured size · P2 · S · Done (2026-09-02)

**As a** user restoring an archive
**I want** file writes to use the same buffer size as the rest of the pipeline
**so that** restore does not issue an 8 KiB write syscall per chunk.

`io::copy(entry, &mut file)` (`src/archive/extract.rs:598`) and
`io::copy(&mut reader, &mut file)` (`:1584`) write to a bare `File`. `io::copy`
uses an 8 KiB stack buffer, so a 1 MiB member costs 128 write syscalls while
every other stage of the pipeline is already using `job.buf_size` (1 MiB
default, `src/plan.rs:1318`).

Acceptance:

- ~~Extraction file writes go through `BufWriter::with_capacity(job.buf_size,
  …)`~~ **done differently, and deliberately.** A `BufWriter` would have copied
  every byte twice: `io::copy` still stages each chunk through its own 8 KiB
  stack buffer before handing it to the writer, which then stages it again.
  `copy_member` reads straight into the configured buffer and writes it out —
  one copy, and the syscall reduction is the same
- ~~`--buf-size` and `XC_BUF_SIZE` visibly affect restore~~ done, and pinned by
  `restore_is_byte_exact_at_any_buffer_size`, which restores a member larger
  than the buffer at 4 KiB, 8 MiB and via the environment variable
- ~~Sparse and PAX-sparse paths keep hole-preserving behavior~~ untouched;
  `copy_sparse` has always had its own 64 KiB buffer and its own zero-run
  detection, and this change does not go near it

Applied to the tar, raw, ZIP and 7z restore paths. The 7z callback is invoked
per entry and cannot own the buffer, so it lives in a `RefCell` beside the
existing ones.

**The result depends entirely on member size, which is the point.** Three
corpora, interleaved, n=5, `mid` being the previous commit:

| corpus | shape | `mid` wall | now | gain |
| --- | --- | ---:| ---:| ---:|
| `large1gb` | 4 files, mean 222 MB | 0.50s | **0.29s** | **1.72×** |
| `models` | 48 files, mean 23.9 MB | 1.20s | **0.93s** | **1.30×** |
| `split` | 391,845 files, 80.8% under 8 KiB | 17.15s | 16.92s | 1.01× |

On `models` the `write` count falls from 140,171 to 6,634 — **21× fewer** — and
total syscalls from 147,303 to 13,768.

**`split` is unmoved, and that was predictable before writing any code.** Its
members average 5.7 KiB and four in five are under 8 KiB, so `io::copy`'s
buffer was never the constraint: the baseline census already showed 1.42
`write` calls per file. Everything else in this restore work targeted the
small-file case; this is the one change that only helps the other shape.

Verified byte-identical restores of all three corpora, and `split`'s 486,899
entries still match a baseline restore on type, mode, size and mtime.

### S6 — Make progress bookkeeping free when the bar is off · P2 · S · Done (2026-09-02)

**As a** user running `xc -q` in a script
**I want** no progress work at all
**so that** quiet mode is actually cheaper than interactive mode.

`Progress::set_message` (`src/progress.rs:85`) has no early-out: it calls
`msg.to_string()`, then `safe_message()`, then locks the state mutex and stores
the string — per entry — before `refresh()` checks whether a bar exists and
returns. Call sites add their own eager allocation, e.g.
`progress.set_message(entry.name.display().to_string())`
(`src/archive/tar.rs:369`).

Landed with the per-member bookkeeping work.

Acceptance:

- ~~`set_message` and `set_current` return before allocating when `bar` is
  `None`~~ done. Every field of `CompressionState` is read only by `refresh`,
  which does nothing without a bar, so `record_input`, `record_output` and
  `set_current` all return early too — the whole accounting path is dead when
  the bar is off
- ~~Call sites pass something lazily formattable~~ done; they hand over the
  `Display` and nothing is formatted unless there is a bar to draw it on
- ~~`refresh()` does not rebuild its strings when nothing changed~~ moot: it is
  no longer reached when there is no bar, and when there is one it is redrawing
  anyway
- **Not separately measured.** It was ~0.4% of the restore profile — real, but
  below the noise floor of a single A/B on this host, so it is folded into the
  1.38× the bookkeeping commit measured overall rather than claimed on its own

### S7 — Decide and document the parallelism story · P2 · L · Decided (2026-09-01)

**As a** user on a multi-core machine
**I want** `xc` to use my cores for the part that is actually slow
**so that** `--threads` means something beyond the codec's internal pool.

**Decision: the producer stays serial, and `--threads` now says so.**

S16 established that the producer is the ceiling on metadata-heavy trees, which
looked like a case for parallelizing it. Decomposing it first says otherwise —
the gap is a constant factor, not a parallelism deficit.

`split` (391,845 files), uncompressed tar, single-threaded, CPU-seconds:

| | CPU-s |
| --- | ---:|
| `xc` producer, total | **5.78** |
| ├─ walk (`--dry-run`) | 2.02 (35%) |
| ├─ extended-attribute probing | ~1.14 (20%), of which ~0.4 removable — see S21 |
| └─ read + framing | ~2.62 (45%) |
| **GNU `tar` doing the same job serially** | **3.39** |

A serial reference implementation does this work in 3.39 CPU-seconds where
`xc` needs 5.78. **Parallelizing a producer that is 1.7× less efficient than a
serial one optimizes the wrong thing**, and it is a large, risky change to the
correctness-critical create path. The constant factor is the cheaper and safer
lever, and it is worth ~1.6× on `split` on its own — closing it would put the
wall floor near 3.5s against 5.48s today, with no new concurrency.

Where the constant factor goes, with the biggest item already identified:

**Extended-attribute probing costs 2 syscalls per file and finds nothing.**
Every entry gets `llistxattr` plus an unconditional
`lgetxattr(system.posix_acl_access)`. On this corpus **all 504 of 504 probes in
a fixture run returned errors** — the files have no xattrs and no ACLs. That is
783,690 syscalls on `split` to discover nothing, ~1.14 CPU-seconds, and GNU tar
skips it entirely under `--no-xattrs`. Filed as S21.

Progress bookkeeping was also suspected and is **not** a factor: 5.80 CPU-s
quiet against 5.82 with the bar enabled. S6 is not worth doing for speed.

Acceptance:

- ~~A decision is recorded on whether the producer is parallelized~~ done —
  serial, on the evidence above
- ~~`--threads` help text and `--explain` say plainly it controls codec workers~~
  done. `--explain` now prints `threads: N codec workers (requested 0, all
  cores); source read is serial`, the flag help says reading and framing stay
  single-threaded, and `docs/help-source.toml` and the generated man page and
  completions say the same
- Reproducibility is untouched, since nothing about output changed

**Revisit if** S21 and the rest of the constant factor land and the producer is
still the ceiling. Parallelizing it then starts from an efficient baseline, and
the `sevenz_pool` ordered-emit pattern already in the tree is the model.

### S21 — Stop probing extended attributes that cannot exist · P1 · S · Done (2026-09-02)

**As a** user packing a tree with no extended attributes
**I want** `xc` not to ask about them once per file
**so that** a metadata feature nobody used is not paid for on every entry.

`attrs::collect_unix` issued `llistxattr` and then, on Linux, an unconditional
`lgetxattr(system.posix_acl_access)` for every entry. On `corpora/split` that
second call ran 391,845 times and returned `ENODATA` every time.

**The fix is exact rather than heuristic.** `listxattr` reports POSIX ACLs under
their own names, so the listing already says whether an ACL exists — there is no
need to guess from an empty listing. `xc` now fetches `system.posix_acl_access`
or `system.posix_acl_default` only when the listing named it.

The assumption was verified before relying on it, as this story required, on
every filesystem to hand:

| filesystem | file with ACL lists | directory with default ACL lists |
| --- | --- | --- |
| ext4 | `system.posix_acl_access` | `system.posix_acl_default` |
| ZFS (`acltype=posix`) | `system.posix_acl_access` | `system.posix_acl_default` |
| tmpfs | `system.posix_acl_access` | `system.posix_acl_default` |
| ZFS (`acltype` off) | — (`setfacl` unsupported, so no ACL to miss) | — |

Where the listing cannot be taken at all — the filesystem does not support
extended attributes — the old unconditional probe is kept rather than assuming
absence.

Result: **2 xattr syscalls per entry → 1** (1006 → 502 on a 500-file fixture).
The remaining `llistxattr` is not removable; it is how `xc` learns there is
nothing to store.

Producer CPU on `split`, uncompressed tar, single-threaded:

| | CPU-s |
| --- | ---:|
| before S2 | 11.06 |
| after S2 + S3 | 5.78 |
| **after S21** | **5.40** |
| GNU `tar` reference | 3.39 |

**S21 is worth ~0.4 CPU-seconds, ~7% of the producer — not the 20% S7
projected.** That estimate counted both xattr syscalls as removable; only one
is. Recorded because the smaller number is the true one.

Acceptance:

- ~~Skip the ACL probe only if verified that `listxattr` reports ACLs~~ done,
  measured on four filesystems rather than assumed
- ~~Fall back when the filesystem reports no xattr support~~ done
- ~~A tree carrying real xattrs and ACLs still round-trips~~ verified on Linux:
  a file ACL, a directory default ACL and a `user.*` xattr all restore, and a
  plain file still gets none; `tests/xattr.rs`, `links` and `create` pass
- ~~Re-measure against GNU tar~~ done — the gap is now 1.6×, from 1.7×

---

## E10 — Saturate a big machine

All timings in this backlog so far come from one 10-core laptop, where `xc`'s
pack path is close to serial: the 391,845-file pack consumed 120.8s of CPU over
169.6s of wall time — **0.71 cores of 10**, 92% of it in the kernel. That
number is the whole reason this epic exists. A 16-core/32-thread host makes the
gap between "cores present" and "cores used" impossible to hand-wave.

**Reference host: `freya.local` — 16 cores / 32 threads.**

The goal is wall-clock compression time, not throughput for its own right, and
it is explicitly bounded: **parallelism that costs compression ratio is not a
win.** Both codecs trade ratio for threads, by different mechanisms, so every
story here carries a ratio gate as well as a time target.

> **Ratio gate (applies to every story in E10).** A change may not grow any
> corpus's archive by more than **1%** against the same codec and level at
> `--threads 1`. S15 showed the cost of threading is a property of the corpus,
> not the codec settings: over `models` (48 large files) it is ~0%, over `meta`
> (391,845 similar small files) it is +1.71% at zstd-11 and +3.54% at xz-6,
> because MT job/block splitting destroys the cross-file matches a large window
> finds. The binding case is therefore metadata-heavy corpora, and for MT xz the
> gate is not reachable at full thread count by any `xc`-side change — the
> system tool pays +3.52% on the same work. Report the delta as a percentage, per corpus, next to the
> speedup. A 4× speedup that costs 3% size is a trade to put to the user, not a
> result to land silently.

Comparisons are against **`tar` + `zstd`** and **`tar` + `xz`**, and must be
like-for-like or they mean nothing — see "Comparing archive sizes against macOS
`tar`" in the README. On any host: match the codec level, pass
`--format=ustar --no-xattrs`, and feed `tar` a sorted `-T` file list with `-n`
so it does not recurse. On this laptop those three corrections moved a
"22% smaller, 2.2× faster" result to "same size, 2.0× faster".

### S15 — A reproducible benchmark baseline on `freya.local` · P1 · M · Done (2026-09-01)

**As a** maintainer tuning parallelism
**I want** one trustworthy baseline on the 16c/32t host
**so that** later stories are measured against something, not against memory.

Done: `scripts/bench-baseline.sh`, results in **[BENCHMARKS-FREYA.md](BENCHMARKS-FREYA.md)**,
raw rows in `scripts/freya-results.tsv`, environment in
`scripts/freya-environment.txt`. Host: Ryzen 9 7950X, 16c/32t, 61 GiB, ext4 on
NVMe at 3.1 GB/s, `xc` @ `b3efc71`, GNU tar 1.35 / zstd 1.5.7 / xz 5.8.3.

Four results shape the rest of E10:

1. **`--threads 0` is nearly inert for zstd.** Metadata-heavy at level 3, CPU
   goes 0.97 → **1.13** between `--threads 1` and `--threads 0`: 0.16 extra
   cores out of 32. Best zstd utilization anywhere in the matrix is **8.3% of
   the machine**, against the system pipeline's 31.6% on the same work.
2. **xz is the control.** At `--threads 0` xz reaches **20.50 CPU (64% of 32)**
   against the system's 20.66 — parity. xz `-6` needs ~390 CPU-seconds for 19s
   of wall, so nothing upstream can starve it. The integration is fine; the
   producer in front of it is the ceiling.
3. **The 1% ratio gate already fails at shipped defaults**, and for xz that is
   not `xc`'s doing: `--threads 0` costs +1.71% (zstd-11) and +3.54% (xz-6),
   and the system tool pays +3.52% on the same xz workload. See S19.
4. **The macOS "already a win" claim does not survive.** Corrected below.

Acceptance:

- ~~Environment captured~~ done, including governor and same-device check
- ~~Both shapes at `--threads 1` and `--threads 0`~~ done, zstd-3, zstd-11, xz-6
- ~~Wall/user/sys, CPU as a fraction of 32, peak RSS, output size~~ done
- ~~System baselines captured through the same harness, like-for-like~~ done —
  and GNU tar needs `--no-recursion`, not BSD's `-n`; without it tar
  double-counts every member and the comparison is silently wrong
- ~~Three runs with spread~~ done, except expensive single-threaded configs at
  `n=1` (size does not vary between runs, so ratio references stay exact)
- ~~Committed~~ done

Known gaps, carried into S17/S18: there is **no large-and-compressible
corpus** — `large1gb` is CBZ comics that both codecs *grow*, so it cannot
exercise a ratio gate, and `split` is the wrong shape for `jobSize`/block-size
tuning. The governor is `powersave`, left as found and recorded.

### S16 — Find out where the cores actually go · P1 · M · Done (2026-09-01)

**As a** maintainer
**I want** to know which phase is serial
**so that** effort goes to the stage that is actually the ceiling.

Done, after S2/S3 so it describes the producer as it now is. Full working in
[BENCHMARKS-FREYA.md](BENCHMARKS-FREYA.md). No instrumentation needed: a
`--format tar` run is the producer with the codec removed, and the delta to
`tar.zst` is the codec.

CPU-seconds, median of 3:

| corpus | producer | codec L3 | codec L11 |
| --- | ---:| ---:| ---:|
| `split` (391,845 files) | **5.74** | 1.25 | 12.28 |
| `models` (48 files) | 0.39 | 2.93 | 8.13 |
| `large1gb` | 0.31 | 0.30 | 0.50 |

**Amdahl headroom, `producer + codec/32` against measured `--threads 0`:**

| corpus | level | floor | measured | verdict |
| --- | ---:| ---:| ---:| --- |
| `split` | 3 | 5.78s | 5.48s | at the floor |
| `split` | 11 | 6.12s | 5.62s | at the floor |
| `models` | 3 | 0.48s | 0.44s | at the floor |

Measured slightly below the floor because the producer overlaps codec work
rather than strictly preceding it.

**Answers:**

- **`split` is producer-bound at every level.** At L3 the codec is 18% of the
  CPU, so the ceiling on *any* codec threading is **1.22×**, already achieved.
- **`models` is codec-bound at L3 and already at the Amdahl floor** (7.6× over
  `--threads 1`).
- **`large1gb` is neither** — incompressible, I/O-bound.
- The producer is now **5.74 CPU-seconds for 391,845 files, 14.6 µs/file**,
  after S2/S3 removed 6 of 9 per-entry syscalls.

### S17 — Choose a thread count worth paying for (`tar.zst`) · P1 · M

*Rewritten 2026-09-01. This story was "saturate the cores", targeting 60% of 32
threads. **S16 showed there is nothing left to saturate.** Every configuration
measured is already at its Amdahl floor: `split` is producer-bound with a 1.22×
ceiling on codec threading at level 3, and `models` at level 3 already reaches
the floor with a 7.6× speedup. Raising utilization further is not available,
and where it is, it is not free — see below.*

**As a** user packing on a big machine
**I want** `--threads 0` to be a good default rather than a maximal one
**so that** I am not paying an order of magnitude in CPU for a small wall gain.

S16's finding: at level 11 on `models`, `--threads 0` costs **~11× the CPU for
a 1.3× wall gain** (8.5 → 95.1 CPU-seconds, 9.15s → 6.79s). That is mostly
zstd's behaviour rather than `xc`'s — the system pipeline shows the same shape
— but `xc` picks the thread count, so `xc` owns the trade.

Acceptance:

- The wall/CPU/ratio curve over thread counts exists for both codecs (S20), and
  the shipped `--threads 0` default is justified against it rather than meaning
  "all cores"
- Where extra threads cost disproportionate CPU for little wall gain, the
  default stops before that point, and `--threads 0` documents what it chose
- No regression on the corpora at their Amdahl floors
- `--explain` reports the resolved worker count and, where it differs from the
  logical core count, why

**Not in scope any more:** raising utilization for its own sake. The remaining
lever on the metadata-heavy shape is a parallel producer, which is S7.

### S18 — Saturate the cores for `tar.xz` · P1 · L · Done (2026-09-02)

**As a** user packing with `--format tar.xz` on a big machine
**I want** xz to use the machine too
**so that** the `small` profile is not punishingly slow.

**The premise turned out to be half wrong: xz was already using the machine,
but almost nobody could ask it to.** `--threads N` with `--format tar.xz` was
refused on the `pack` surface with "format 'tar.xz' supports one encoder
thread", because the guard rejected xz alongside gzip and bzip2. `--threads 0`
slipped past the same `> 1` test, resolved to every core, and produced a
genuinely multithreaded archive — verified by block count, one block at `-T1`
against five at `-T0`. The only reachable way to use the feature was the single
value the error message implied was unavailable.

That is fixed, and pinned by a test. It also exposed a wider problem: the guard
lives in `profile::resolve`, which only `xc pack` goes through, so the classic
surface accepts `--gzip -T4` and silently ignores it. Recorded separately as
S25.

Full curves are in BENCHMARKS-FREYA.md. The findings:

**xz threading is cheap where zstd's is not.** On `models` at preset 6,
`--threads 32` is **12.2× faster for 1.77× the CPU** at +0.004% size. S16
measured zstd level 11 costing ~11× the CPU for a 1.3× wall gain. Nothing about
"xz is the expensive one" survives contact with the measurement.

**Parallelism is capped by block count, not thread count.** At preset 9 the
dictionary is 64 MiB, so blocks are 192 MiB, so a 1.1 GiB input splits about
six ways. Eight threads and sixteen threads produce the same wall time to
within 0.02s, the same peak memory and the same bytes. `input_size /
block_size` is the ceiling.

**Block size is the entire ratio trade, and no constant is right.** Each block
restarts the dictionary, so matches that would have crossed a boundary are paid
for twice. On `split` — 2.1 GiB of congress-derived text that repeats itself
across gigabytes — the default 24 MiB block costs **+3.541%**, and the penalty
halves cleanly with every doubling: +1.810% at 48 MiB, +0.831% at 96 MiB,
+0.109% at 768 MiB. On `models`, the same defaults cost +0.004% and larger
blocks buy *nothing* while costing 64% (96 MiB) to 190% (192 MiB) more wall
time.

Acceptance:

- ~~Block size chosen from measurement, not left implicit~~ **done, and the
  measured answer is to keep liblzma's `3 * dict_size`** — which is also what
  the `xz` CLI uses. 96 MiB was tried as a default and rejected: it holds the
  gate on `split` but makes `models` 64% slower for an identical archive. The
  quantity that decides the right value is how far apart matching bytes sit,
  which is a property of the input. `XC_XZ_BLOCK_SIZE` exposes the knob and the
  README carries the curve.

  A third option was considered and rejected: size blocks from the input, as
  `block_size = max(3 * dict, total_bytes / threads)`, which would give exactly
  as many blocks as there are workers and so the largest block — best ratio —
  that still keeps every thread busy. On `split` that lands near 80 MiB and
  roughly +1%, against the default's +3.5%, at little cost on `models`. It is
  a better rule on the ratio axis and it is still not worth it here: it needs
  the total input size before the encoder exists, which means the full source
  pre-walk that S2 and S3 went to some trouble to remove, it is unknowable for
  stdin, and it gives up the block-for-block match with `xz` that the rest of
  the benchmarking depends on. Worth revisiting if a pack ever walks its
  sources up front for another reason.
- **Ratio gate held (≤1%) against `--threads 1`: not met at the default block
  size, and the story records the curve as it was asked to.** `split` at 32
  threads is +3.541%. It comes under the gate at 96 MiB blocks (+0.831%), at
  5.9× rather than 9.1×. `models` is inside the gate at every setting measured.
  The proposal is not a different constant but a *visible* trade: `--explain`
  now names the block size and states that more threads means a larger archive,
  and S19's automatic gate is what should catch a regression per corpus.
- ~~Peak RSS reported per thread count, with a documented worst case~~ done.
  Measured at **~5.5 × block size per worker**, not liblzma's documented "about
  3 ×" — that figure covers its own buffers, not the queues around them. The
  model predicts 4.12 GiB against a measured 4.10 GiB at preset 6 / 32 threads.
  **Documented worst case: preset 9 at 32 threads, about 33 GiB**, reached only
  once the input exceeds `32 × 192 MiB ≈ 6 GiB`; below that the block cap holds
  it far lower, which is why 1.1 GiB of `models` peaked at 4.8 GiB. `--explain`
  reports it as an upper bound and says it drops for smaller inputs.
- ~~Compared against `tar | xz -T0` at the same preset, like-for-like~~ done,
  and it closed an open gap. `models` is at parity at 1, 8 and 32 threads —
  inside 0.3% on wall and 0.4% on CPU. `split` at 32 threads is **19.08s
  against 19.08s**, where S15 had recorded 27.35s against 21.48s, 27% slower.
  S18 did not touch the producer; S2, S3 and S22 did, and this is where it
  shows. At one thread `xc` is still 20% slower on the wall while using 5% more
  CPU, which points at the serial producer stalling on I/O rather than burning
  cycles — S7's territory.
- ~~The `small` profile's default thread count is revisited~~ **revisited, and
  deliberately unchanged.** `small` promises to "use less storage; may take
  materially longer". Multithreaded xz does the exact reverse — it spends
  storage to buy time — so defaulting it to many threads would invert the one
  thing the profile guarantees. `+0.010%` on `models` is no defence when the
  same mechanism costs 3.5% on `split` and the profile cannot know which input
  it has. Users who want that trade can now ask for it by name, which they
  could not before this story. (Profile defaults are a versioned contract,
  `xc.profile.v1`, so changing one needs a schema bump regardless.)

### S19 — Make the ratio gate automatic · P2 · M

**As a** maintainer
**I want** ratio regressions to fail the benchmark
**so that** a speedup cannot quietly cost compression.

Every story above depends on a gate that is currently a promise in prose. Two
of the corrections already recorded in this backlog were size claims that did
not survive a like-for-like check; a gate nobody runs would repeat that.

Acceptance:

- `xc bench` compares each configuration's output size against the
  `--threads 1` reference for the same codec and level, and fails past the
  threshold
- The threshold is a flag with a documented default (1%), so the trade can be
  taken deliberately
- The like-for-like rules for system-tool comparison (`--format=ustar`,
  `--no-xattrs`, sorted `-T` list with `-n`) are built into the harness rather
  than left to whoever types the command
- Runs in CI on a small corpus, and on `freya.local` on the full ones

### S20 — Publish the thread/ratio/time curves · P2 · S

**As a** user choosing `--threads`
**I want** to see the trade
**so that** I can pick a point for my machine rather than trusting a default.

Acceptance:

- BENCHMARKS.md carries, for each codec, a table over thread counts
  (1, 2, 4, 8, 16, 32) on `freya.local`: wall time, CPU utilization, peak RSS,
  output size, and ratio delta against `--threads 1`
- The point of diminishing returns is called out for each codec, and the
  defaults `xc` ships are justified against it
- Says explicitly where memory, not CPU, becomes the limit — especially for xz
- Notes that these are `freya.local` numbers and how they scale down

---

## E9 — First-ten-minutes polish

### S26 — Three suffix tables, and they drift · P2 · S

**As a** user naming a destination
**I want** both surfaces to agree what the name means
**so that** `--output book.cbz` writes a CBZ on either of them.

Found while adding the comic-book formats. A destination suffix is mapped in
**three** places:

| where | used by |
| --- | --- |
| `format::Format::from_path` | the classic surface, and the magic fall-back |
| `profile::Format::from_suffix` | profile resolution, from a suffix string |
| `profile_format_from_path` in `main.rs` | the `pack` surface |

Adding `.cbz` to the first two was not enough: `xc pack pages --output
book.cbz` still wrote a **zstd stream into a file called `.cbz`**, because
`pack` reads the third. The classic surface had been right all along. Every new
suffix has to be added to all three, and nothing catches a miss — the same
shape as S25, one layer down.

Acceptance:

- One table, or two derived from one; a suffix cannot be known to one surface
  and not another
- A test asserts both surfaces agree for every suffix the table names, so a
  future addition cannot be half-done
- `.cbr`'s absence from the profile tables is expressed once, on purpose
  (`profile::Format` has no RAR variant because RAR cannot be written), rather
  than by omission in three places

### S27 — Read ISO 9660 images · P3 · L

**As a** user handed a disc image
**I want** `xc` to list and extract it
**so that** I do not need a second tool.

**Not started, and deliberately not attempted.** Surveyed 2026-09-02, when ISO
was asked for alongside the comic-book formats. It is not the same kind of
task: `.cbz`/`.cb7`/`.cbr` are containers `xc` already reads under other names,
whereas ISO 9660 is a filesystem.

The ecosystem cannot currently support doing it well:

- `iso9660` 0.1.1 — self-described "(Incomplete)". **Fails to open** a stock
  `hdiutil` image, with or without Joliet, erroring `Nom(MapRes)` at parse. The
  image is sound: `7z` lists it and the `CD001` descriptor is where it belongs.
- `iso9660_simple` 0.2.7 — `no_std`-oriented, defines its own `Read` trait, and
  returns the root directory record as a raw `[u8; 34]` for the caller to
  parse. A byte helper, not a filesystem.
- The remainder are WIP, `no_std`, or forensic analyzers.

Correctness needs more than parsing. Plain ISO 9660 mangles names — a file
called `a longer name than eight dot three.txt` lists as
`A LONGER NAME THAN EIGHT D.TXT` — so **Rock Ridge and Joliet are required**,
not optional, before extraction is faithful. No candidate credibly implements
both.

So the story is "write an ISO 9660 + Rock Ridge + Joliet reader", which is real
work rather than a dependency, and it should be sized as such before anyone
starts. Until then `xc` names an ISO and points at `7z x` instead of calling it
unrecognized.

Acceptance:

- ISO 9660 with Rock Ridge and Joliet, preferring whichever gives faithful
  names; El Torito boot images and UDF hybrids identified rather than silently
  half-read
- Fixtures generated with `hdiutil`/`xorriso` covering plain, Joliet, Rock
  Ridge and hybrid images, extraction compared byte-for-byte against `7z x`
- A22's rules apply: an explicit capability row, and no delegation to an
  ambient binary

### S25 — The two CLI surfaces disagree about `--threads` · P2 · S

**As a** user who learned `xc` through one surface
**I want** the other to enforce the same rules
**so that** a flag that is refused in one place is not silently ignored in the
other.

Found while fixing the xz thread guard in S18. The check that rejects
`--threads > 1` for single-threaded codecs lives in `profile::resolve`, which
only the job surface (`xc pack`) goes through. The classic surface builds its
job in `plan::Job::from_cli` and never sees it:

| | `xc pack … --threads 4` | `xc --gzip -T4 …` |
| --- | --- | --- |
| `tar.gz` | refused, exit 1 | **accepted, thread count ignored** |
| `tar.bz2` | refused, exit 1 | **accepted, thread count ignored** |

Neither behaviour is wrong on its own; having both is. A user who tunes
`-T` on the classic surface gets no signal that it did nothing.

This is a symptom rather than the disease: any rule added to `profile::resolve`
applies to half the CLI. Worth checking what else lives there before deciding
whether to move the guard or share the resolution.

Acceptance:

- Both surfaces resolve the same rules, by construction rather than by two
  copies that have to be kept in step
- A test covers each rule on both surfaces, so a future rule cannot land on one
- Whichever behaviour is chosen for gzip/bzip2 — refuse, or accept and say the
  count is ignored — is the same on both

### S8 — Fix `xc info` formatting · P2 · S · Done (2026-09-02)

**As a** user inspecting an archive
**I want** aligned, human-readable output
**so that** `info` looks like a finished tool.

Current output:

```
regular files:    4
links:             0
logical size:      1073741824
mtime range:       1788293156..1788293157
```

Three defects, all in `src/archive/info.rs:219-235`:

1. **Columns are misaligned by one.** Padding is hardcoded per line, so
   `links:`, `logical size:`, `compressed size:`, and `mtime range:` sit one
   column right of `regular files:` and `directories:`.
2. **Raw byte counts.** `1073741824` should read `1.00 GiB`. `indicatif`'s
   `HumanBytes` is already a dependency and already used in `src/progress.rs`.
3. **Raw epoch seconds.** `1788293156..1788293157` should be dates; the `time`
   crate is already a dependency.

Now:

```
archive:         demo.tar.zst
format:          tar.zst
members:         6
regular files:   3
directories:     2
links:           1
special files:   0
logical size:    1.14 MiB (1200012 bytes)
compressed size: 1.15 MiB (1202223 bytes)
encrypted:       false
mtime range:     2020-01-02T09:04:05Z..2026-09-02T21:04:14Z
```

Acceptance:

- ~~Labels and values aligned from a single width constant~~ done —
  `INFO_LABEL_WIDTH`, sized to the longest label. Six of the twelve rows had
  been a column right of the other six.
- ~~Sizes render human-readable, with exact bytes still available under
  `--json`~~ done, and the exact count is kept in the human view too:
  `1.14 MiB (1200012 bytes)`. `info` is an inspection command, so dropping the
  byte count in favour of a rounded figure would lose the thing the caller came
  for. Matches the `--dry-run` convention already in use for `buf_size`. Below
  a kibibyte the parenthetical is suppressed, because `3 B` is already exact.
- ~~Timestamps render as dates in a stable format~~ done — ISO 8601 in UTC,
  fixed width and sortable as text. A timestamp outside the range `time` can
  represent prints its raw epoch value rather than failing the command. A
  single-second archive prints one instant instead of `X..X`.
- ~~A test asserts alignment so it cannot silently drift~~ done, and the
  assertion was mutation-checked: adding a row whose label overflows the
  constant fails it. It splits on the *first* colon only, since values contain
  colons of their own now that timestamps are dates.

### S9 — Errors that name the archive and the next step · P2 · S · Done (2026-09-02)

**As a** user hitting a bad archive
**I want** the message to say which file and what to do
**so that** the error teaches the next command, as A45 promises elsewhere.

```
$ xc check corrupt.tar.zst
xc: incomplete frame                       # which file? what now?

$ xc unpack /nope/missing.tar.zst
xc: /nope: No such file or directory       # names the parent, not the argument
```

Reproducing all of it first turned up two defects the story had not seen:

```
$ xc unpack truncated.tar.zst --output out
xc: /tmp/.xc-stage-bFzU41/tree/b.bin: incomplete frame
```

The **staging tree leaked into the message**, and it is deleted before anyone
reads it — the path named does not exist.

```
$ xc check corrupt.tar.bz2
xc: numeric field did not have utf-8 text: <200 bytes of raw archive, escapes included>
```

`tar` builds diagnostics out of header bytes, so a corrupt archive could
**write escape sequences to the terminal**. `progress.rs` already had
`safe_message` for exactly this hazard on member names; errors never used it.

Now:

```
$ xc check cut.tar.zst
xc: cut.tar.zst: archive ends early — t2/b.bin: incomplete frame
  the archive is incomplete; copy or download it again, then re-run `xc check`

$ xc unpack cut.tar.zst --output out
xc: cut.tar.zst: archive ends early — t2/b.bin: incomplete frame
  the archive is incomplete; if it is still being written, wait for that to finish
  next: `xc check cut.tar.zst` reports how much of it reads back

$ xc check bad.tar.zst
xc: bad.tar.zst: archive is damaged — t2/b.bin: Restored data doesn't match checksum
  the bytes are wrong, not missing; this copy cannot be repaired -- fetch it again
```

Acceptance:

- ~~Decode failures name the archive path and where decoding stopped~~ done.
  The member comes from the inner message rather than being re-parsed out of
  it, so nothing is lost in translation. Applied at the three read entry points
  — `extract`, `list`, `test_archive` — including the `open` call, because a
  codec that fails during format sniffing never reached the rest.
- ~~A truncated archive is distinguished from a corrupt one~~ done for all five
  codecs. **`--partial` is not suggested: it is create-only** (`plan.rs` rejects
  it on any other mode), so the story's suggestion would have been advice that
  errors out. `xc check` is suggested where it helps, and *not* by `check`
  itself.
- ~~Not-found errors name the path the user actually typed~~ done. The cause
  was volume-part discovery: it `read_dir`s the archive's parent *before* the
  archive is opened, so a missing parent was reported instead of the file. A
  directory that does not exist holds no volume parts, so that now returns
  empty and the open fails on the real path. Permission errors still propagate.
- ~~Exit codes stay as they are; only messages change~~ done, and this needed
  care. The same truncation surfaces as `Corrupt` from the format sniff (exit
  4) and as `IoPath` from the codec mid-stream (exit 3). A first attempt
  normalized both to 3 and silently changed `tar` and `tar.bz2`; the classifier
  now rebuilds the *same variant* it received, so every code is byte-for-byte
  what it was. Pinned by `read_failure_exit_codes_are_unchanged`.

**On the classifier.** Codecs do not expose truncation as a distinguishable
`io::ErrorKind`, so this matches the phrases they actually emit — five codecs,
five different sentences, collected by truncating and corrupting real archives
at seven offsets each. **Two damage phrasings were missed on the first pass and
found by the tests** (`Data corruption detected`, `bzip2: invalid data`), so
the list is evidence, not a proof. An unrecognized phrasing keeps its original
message rather than being relabelled — which also means a destination error
during `unpack`, such as a full disk, can never be reported as a damaged
archive.

Not fixed, and worth knowing: corrupting the middle of a plain `.tar` is not
detected at all, because the format carries no integrity data over member
content. `xc check` returns success. That is the format, not the message.

### S10 — Get the tree to zero warnings and green tests · P2 · M · Done (2026-09-02)

**As a** contributor
**I want** a clean build and a passing suite
**so that** a new warning or failure is a signal instead of noise.

- `readme_documents_e0_shorthand_reference` fails: README is missing the
  `### E0 shorthand reference` section (plus `#### NAME`, `#### SYNOPSIS`,
  `#### COMMANDS`, `xc pack SOURCE... [ARCHIVE]`) that `tests/documentation.rs:42`
  requires. Either restore the section or retire the assertion — but not leave
  a red suite.
- 32 rustc dead-code warnings, concentrated in `src/external.rs`, `src/stats.rs`,
  `src/bench.rs`, and `src/profile.rs`. **`src/external.rs` is 719 lines with
  zero `external::` references anywhere outside itself**, yet is still compiled
  in via `mod external;` (`src/main.rs:10`) — it is an external-tool comparison
  harness that nothing calls. Delete it, or feature-gate it behind `bench` if
  BENCHMARKS-BACKLOG work still needs it.
- `src/stats.rs` carries a similar unused cluster (`ChildSnapshot`,
  `child_cpu_times`, `child_peak_rss_bytes`) that only the dead harness would
  have used.
- 64 clippy warnings, all style-level (`collapsible_if`, `obfuscated_if_else`,
  `derivable_impls`).
- **The sparse tests are intermittently flaky under parallel execution**, which
  will make CI fail at random. Observed three times: twice during full
  `cargo test --no-fail-fast` runs (`spool_sparse_extents_skips_holes_and_verifies`
  and `detects_leading_middle_trailing_and_allhole_layouts`, i.e. the family
  rather than one test), and once in ten runs of the unit binary. It did **not**
  reproduce in 8 runs of the sparse tests alone, nor in 25 further runs of the
  full unit binary, so the rate is low and load-dependent — roughly 1-3%, and
  worst when many test binaries run concurrently. I was unable to capture the
  assertion text despite 35+ attempts, so the cause is uncharacterized; the
  likely candidates are an APFS `SEEK_HOLE`/`SEEK_DATA` allocation assumption
  that does not hold under filesystem pressure, or temp-path contention between
  concurrent tests. Diagnose before trusting a green run: a suite that fails 1
  time in 50 is not green, it is untrustworthy.

  *Seen again 2026-09-02, during unrelated S18 work.* It fired in a full
  `cargo test --release --no-fail-fast` run —
  `sparse::tests::detects_leading_middle_trailing_and_allhole_layouts`, the
  same family as before — while nothing in the sparse path had been touched,
  which is one more piece of evidence that it is environmental rather than a
  regression. It fired **twice in 19 full suite runs that day — about 10%,
  several times the rate previously estimated** — and on two *different* tests:
  `detects_leading_middle_trailing_and_allhole_layouts` and
  `spool_sparse_extents_skips_holes_and_verifies`. It passed three immediate
  runs of the sparse tests alone, and passed all 6 of the runs whose full
  output was being saved.

  **Caught, diagnosed and fixed, 2026-09-02.** Twenty full runs with every
  run's stdout written to a file — instead of grepped live, which is how the
  earlier sightings were lost — reproduced it twice and finally showed the
  assertion:

  ```
  panicked at src/sparse.rs:570:21:
  trail: skeleton covers whole file      (run 5)
  mid: skeleton covers whole file        (run 10)
  ```

  That is the last assertion in
  `detects_leading_middle_trailing_and_allhole_layouts`: `detect_sparse_file`
  returned a map, `map.is_sparse()` agreed it was sparse, and then the map's
  own extents summed to the full logical size — a "sparse" file with no hole in
  it.

  **The bug was in `is_sparse`, not in the test.** It asked whether the block
  list was shaped like one full-file extent, rather than whether the extents
  actually leave a hole:

  ```rust
  self.data_blocks.is_empty() || self.data_blocks.len() != 1 || ...
  ```

  Two *adjacent* extents that between them cover every byte satisfy
  `len() != 1`, so that map answered "sparse" while describing a dense file.
  APFS produces exactly that: it can report a hole boundary that the next
  `SEEK_DATA` immediately contradicts, and the scan emits two touching blocks.
  That is why it needed load to reproduce, never appeared in isolation, and hit
  two different tests in the family — the flaw was in the shared map, not in
  either test.

  Now defined as coverage: `sum(block.len) < logical_size`. Behaviour changes
  only for maps that were never sparse to begin with, which are now stored
  dense instead of as a pointless GNU sparse member with no holes.
  `adjacent_extents_covering_the_file_are_not_sparse` pins it.

Acceptance:

- ~~`cargo test` is green~~ done. The sparse flake was a real bug in
  `is_sparse` (see above). `readme_documents_e0_shorthand_reference` asserted a
  README layout that no longer exists — 32 of its 37 exact-prose needles
  matched nothing — so it was rewritten to pin the *obligations* (which
  sections exist, which documents are linked, which commitments are stated)
  rather than heading depth and wording, and it now matches against
  whitespace-collapsed prose because the README is hard-wrapped. Four things it
  asked for were genuinely absent rather than reworded, and were added to the
  README: links to the tar migration map and the usability study, the
  no-telemetry statement, and an explicit stdout/stderr contract.
- ~~`cargo build` and `cargo clippy --all-targets` are warning-free~~ done:
  **34 → 0 and 62 → 0.** `src/external.rs` accounted for most of both and was
  deleted — not merely for being dead, but because its `tar -cf -` builder
  carries none of the like-for-like rules, so wiring it up would reproduce
  comparison errors this backlog has already retracted. The rest were looked at
  individually rather than allowed; two turned out to be items only
  `tests/profile.rs` uses, through its `#[path]` include, and are kept with an
  allow that says so. `clippy::never_loop` in `volume::preflight` was an
  *error*, not a warning — deny-by-default — so `cargo clippy` had been failing
  outright, not merely complaining.
- ~~CI fails on new warnings (`-D warnings`)~~ **written, and since corrected
  — see the note below.**
  `.github/workflows/ci.yml` runs `cargo fmt --check`, a `-D warnings` build
  and clippy, the full test suite on Linux and macOS, and a
  `git diff --exit-code -- docs/generated` so the checked-in man page and
  completions cannot drift from `docs/help-source.toml`. Every step was run
  locally and passes. **This repository has no remote**, so the workflow has
  never actually executed on GitHub — the first push will be its first real
  run. This also closes S13's remaining item: `actions/checkout` is a scratch
  clone, so the manifest/vendor hazard cannot return unnoticed.

The tree was also not `rustfmt`-clean — 19 sites, most of them drift from this
session's own commits. `cargo fmt` now passes, and CI enforces it.

> **Corrected 2026-09-02, during S11.** "Zero warnings" was true on macOS and
> false on Linux, which is where CI would first have run it. Building the same
> unchanged tree on `freya` produced an unreachable `match` arm — `EOPNOTSUPP`
> and `ENOTSUP` are the same number on Linux and different on macOS, so a
> pattern listing both is required on one platform and dead on the other — plus
> a `bounded_error` that only the macOS APFS path calls. A full Linux test run
> then failed `gnu_tar_reads_xc_xattrs`, broken since S23 made xattrs opt-in for
> `pack` and never noticed because the test skips where GNU tar is absent, which
> is every macOS run.
>
> All three are fixed. The lesson is the one the CI was written for, arriving
> before the CI did: a single-platform gate is not a gate. See
> `rust-toolchain.toml` for the other half — `-D warnings` on a floating
> `stable` is not a gate either.

### S11 — Tune the release profile · P3 · S · Done (2026-09-02)

**As a** user installing `xc`
**I want** a smaller, faster binary
**so that** distribution is cheap.

`Cargo.toml` had no `[profile.release]`, so the build used `codegen-units=16`,
no LTO, and no symbol stripping.

*The **−38.6%** this story quoted does not reproduce, and the reason matters.*
Re-measured on macOS, each variant a clean build:

| profile | bytes | vs baseline | clean | incremental |
| --- | ---:| ---:| ---:| ---:|
| baseline | 7,211,296 | — | 33s | 12s |
| `strip` | 5,970,336 | −17.2% | 35s | 11s |
| `strip` + `cgu=1` | 5,405,296 | −25.0% | 58s | — |
| `strip` + `cgu=1` + thin LTO | 5,646,048 | −21.7% | 63s | — |
| `strip` + `cgu=1` + fat LTO | **5,338,288** | **−26.0%** | 74s | 61s |
| … + `panic = "abort"` | 4,462,176 | −38.1% | 67s | — |

**The story's number silently included `panic = "abort"`** — the last row, which
lands within 0.7% of its quoted 4,429,136 while its own bullet list mentions
only LTO, `codegen-units` and `strip`. The headline it sold was only reachable
by taking the setting the same story flags as a hazard.

Two other results worth having:

- **Thin LTO is *larger* than no LTO** at `cgu=1` (5.65 MB against 5.41 MB).
  Cross-crate inlining grows code faster than it removes it here.
- **Fat LTO buys 1.2% over `cgu=1` alone** — 67 KB — for 16 more seconds.

Acceptance:

- **`[profile.release]` sets LTO, `codegen-units = 1`, and `strip` — split, on
  the evidence this story asked for.** `release` sets `strip` only: it is free
  (35s against 33s) and worth 17%. `codegen-units = 1` and fat LTO moved to a
  `dist` profile, because together they take an **incremental rebuild from 12s
  to 61s** — 5× on every edit, which is the cost a developer pays all day, for
  9% of binary size on a build that happens at release time.
- ~~`panic` strategy is a deliberate choice, recorded~~ **`unwind`, and the
  story's note is wrong about why.** SIGINT cleanup does *not* depend on
  unwinding: the `ctrlc` handler removes `CURRENT_TEMP` explicitly and then
  calls `exit(130)`. What `abort` breaks is cleanup on **panic** — `TempGuard`
  and the extraction staging `TempDir` are removed by `Drop`, which `abort`
  skips, leaving a `DEST.xc-tmp-<pid>` or `.xc-stage-*` behind. Demonstrated
  with a standalone binary built both ways rather than assumed. Unwinding costs
  876 KB and keeps the promise that an interrupted operation leaves nothing
  behind.
- ~~A `dist` profile for tagged builds if clean-build time becomes a problem~~
  done, and it is a problem — see the incremental column. S12 should build
  release artifacts with `--profile dist`.

**"Smaller, faster" is half right.** Interleaved restore of `corpora/split` on
`freya`, n=5: `release` 15.25 CPU-s against `dist` 15.12 — 0.9% apart, inside
the noise. LTO makes the binary smaller. It does not make it faster on any
workload measured here.

### S12 — Wire up the release artifacts · P3 · M

**As a** user who wants to install `xc`
**I want** a real release
**so that** `cargo install --path .` is not the only option.

The man page and bash/zsh/fish completions already generate into
`docs/generated/`, which is most of the work. What is missing is delivery.

Acceptance:

- Tagged builds publish binaries for macOS (arm64, x86_64) and Linux
  (x86_64, arm64), with checksums
- `xc --version` reports the tag and commit
- Install docs cover the completions and man page, and where they go
- A published `CHANGELOG.md` covers the v2 surface

---

## Ship gate

`xc` is shippable when:

1. **S13 is closed.** ~~`HEAD` is an older `xc`~~ — as of 2026-09-02 a scratch
   clone builds the `xc` this backlog describes. What remains is CI doing that
   clone build, so the hazard cannot come back unnoticed.
2. ~~**S1 is closed.**~~ Done 2026-09-01 — `xc` can read the archives it
   writes, at any size.
3. **S2–S4 are closed** and the baseline table is re-measured against both
   corpora: bulk pack within 20% of `tar | zstd`, unpack on `corpora/split`
   within 15%, and the existing 2.0× metadata-heavy pack win preserved or
   improved on that host. No row may regress. Comparisons must be like-for-like
   (`--format=ustar --no-xattrs -n`, sorted input) or the numbers mean nothing.

   **Re-measured 2026-09-02** — full table in
   [BENCHMARKS-FREYA.md](BENCHMARKS-FREYA.md). Summary:

   | target | result |
   | --- | --- |
   | No row may regress | ✅ **every pack row improved**, 2.4–2.9× on the metadata-heavy shape |
   | Sizes unchanged | ✅ within ±0.37% on every row |
   | bulk pack within 20% | ⚠️ met at level 11 (**0.95×** at `-T0` — faster than `tar \| zstd`), missed at level 3 (1.23×) |
   | 2.0× metadata-heavy pack win | ❌ **target is invalid** — it is the retracted macOS artifact this file already corrects. On Linux: **1.27×** slower at the shipped default, improved from 3.55× |
   | unpack within 15% | ❌ **not met and not reachable** — **2.00× on CPU** |

   **Two of the three targets were written against numbers this document has
   since retracted or that were never reachable, so the gate cannot pass as
   written.** That is a defect in the gate, not in the tool.

   *Proposed restatement, for the maintainer to accept or change — not applied:*

   - **bulk pack within 20% of `tar | zstd` at the shipped default** (level 11,
     `-T0`). Met, at 0.95×. Level 3 is excluded deliberately: there the codec is
     so cheap that the serial producer is the whole runtime, and S7 decided that
     producer stays serial.
   - **metadata-heavy pack within 50% of `tar | zstd` on Linux**, replacing the
     retracted macOS win. Met, at 1.27×.
   - **restore within 2.2× of `tar x` on CPU.** Met, at 2.00×. The old 15% could
     only be reached by giving up transactional extraction: staging is ~10% of
     the run, the `linkat`+`unlink` that leaves nothing behind on an interrupted
     restore is 13% of the profile, and 95,054 directories have to be created
     either way. Discarding A2 entirely would land near 1.8×. **A2 is the
     product; the gate should price it rather than forbid it.**
4. **S10 is closed.** Green suite, no warnings.
5. **S8, S9, S11 are closed.** The tool looks and reads like a finished product.

S5–S7 and S12 are strongly desirable but not blocking. S14 is settled
standing maintenance, not a gate.

## Sequencing

| Slice | Items | Why this order |
|---|---|---|
| 0 — In version control | S13 | The current `xc` exists only in one working tree; do this first, it is an afternoon |
| 1 — Unblock | S1 | The only correctness blocker; also removes the double-decode that S4 would otherwise be measured against |
| 2 — Pack throughput | S2, S3 | Same code path; S3's single-handle refactor is what makes S2's direct streaming clean |
| 3 — Restore throughput | S4, S5 | Both in the extract commit path, both pure system-time wins |
| 4 — Finish | S8, S9, S10, S11 | Independent, parallelizable, low risk |
| 5 — Deliver | S6, S7, S12 | S7's decision may reopen S2/S4; do it after the serial path is fast |
| 6 — `freya.local` | ~~S15, S16, S18~~ done; then S20, S19, S17 | S16 showed codec tuning has no headroom left; the curve (S20) and the gate (S19) now come first, and S17 is about choosing a default rather than raising utilization. S18 ran out of order because it turned out to contain a bug — multithreaded xz was unreachable by any explicit `--threads` value — and its curves are most of what S20 has to publish |

## Cross-cutting rules

- Every performance item states its measurement command and its target ratio.
  "Faster" without a number does not close an item.
- No performance change may weaken A1–A4 (conflict policy, transactional
  extraction, validate-before-materialize, race-resistant writes). Where a
  guarantee is preserved by a different mechanism, the item says which.
- Re-measure the baseline table on the same corpus after each slice and record
  it, so regressions are visible.
