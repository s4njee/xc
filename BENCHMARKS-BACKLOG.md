# xc — benchmark program

The tracking document for benchmark work: epics and user stories, `[ ]` open,
`[x]` landed, `[~]` in flight. Story IDs continue [backlog.md](backlog.md)'s
B-series (new stories start at B25); epics continue its E-series. Landed
stories keep their full acceptance criteria in backlog.md — this file records
their status and carries only the *open* work in detail.

**The parity target is xsync** (`../xsync`), which has run several full cycles
of a measurement program against real corpora on five machines and three
operating systems, and paid for its methodology in voided sessions. The two
projects ended up ahead of each other in complementary ways:

- **xc put measurement in the binary first.** Wall/CPU/RSS/phases (B1–B4),
  repetition with median and spread (B5), interleaved sweeps (B6), environment
  capture (B16), deterministic corpora (B12/B24), shape reporting (B13) —
  all landed. xsync only just filed its equivalent (its backlogv4 story 4.29
  notes the engine takes *zero* clock readings).
- **xsync put discipline in the harness.** Paired same-run baselines, a
  noisy-row policy, bracketed controls, drift detection, an independent
  verification oracle, device byte budgets, and a regression gate with a
  refuse-on-mismatch policy. xc has none of these.

This file imports the second half. The governing idea from backlog.md still
holds — every story *measures* something, *controls* a confounder, or
*records* context — plus one rule xsync's history adds: **a result that
cannot be trusted must be visibly untrustworthy.** Noisy, voided, drifted,
and failed rows travel with the data, in every output format, or they will be
quoted as clean.

Provenance pointers reference `../xsync/backlogv4.md` (stories 4.x),
`../xsync/TUNING-TASKS.md` (T-tasks), `../xsync/benches/README.md` (harness
policy), and `../xsync/BENCHMARKv2.md` (the lab notebook where the accidents
are recorded).

## Scoreboard

| Discipline | xsync | xc today | Story |
|---|---|---|---|
| In-binary wall / CPU / RSS / phase timing | filed, not built (4.29) | **landed** | [x] B1–B4 |
| Median + spread over ≥N reps, raw samples exported | landed | **landed** | [x] B5, B9 |
| Interleaved sweep execution | landed (`schedule`) | **landed** (`bench.rs:2662`) | [x] B6 |
| Environment capture with git SHA | landed | **landed** | [x] B16 |
| Deterministic seeded corpora | private real corpora; twins only filed | **landed, ahead** | [x] B12, B24 |
| Workload shape in results | filed (4.39) | **landed** | [x] B13 |
| External-tool comparison with child rusage | landed (paired rsync) | in flight | [~] B14 |
| Noisy-row policy (flagged, never gate-able) | landed (MAD/median > 15%) | spread shown, nothing flagged | [ ] B19 |
| Bracketed controls + session drift stamping | landed | none | [x] B26 |
| Failed runs reported as results | invariant | untested guarantee | [ ] B34 |
| Cold/warm cache control | partial (blocked on privileges) | warm/memory only | [ ] B18 |
| Cache residency measured, not trusted | filed (4.36) | none | [ ] B29 |
| Device write budget + between-arm probe | filed (4.38), after a voided session | none | [ ] B27 |
| Independent verification oracle | landed (bench crate bans engine dep) | self-verifying | [ ] B25 |
| Paired ratios as the cross-run currency | landed (gate policy) | absolute times | [ ] B31 |
| External corpus pinning + drift detection | landed (T0.1/T0.3) | none | [ ] B33 |
| Saved baselines / regression gate / CI | gate built, unwired | none — and **no CI at all** | [ ] B15, B17 |
| Build provenance guard (dirty/stale refusal) | `-dirty` stamped; `assert_binary_is_current` | SHA only, no dirty flag | [ ] B30 |
| Standing OS counters (faults, syscalls proxy) | filed (4.35), after interposer pain | none | [ ] B28 |
| Documented methodology | BENCHMARKv2 + benches/README | none | [ ] B20 |
| The flagship question: the missing `-T0` speedup | n/a | **unblocked** — B1 and B24 landed | [ ] B22 |
| LZMA2 threading granularity and worker lifecycle | mature block/thread model | 7z path is per-entry; pool has no backpressure/join | [ ] B35 |

---

## E8 — Statistical honesty

What xsync's voided sessions paid for. Everything here makes an existing
number more trustworthy without adding a single new metric.

### B19 — Noise detection · M

- [ ] Open — carried from backlog.md E7, with the policy hardened.

**As a** user
**I want** xc to tell me when a number was produced under conditions unfit
for benchmarking
**so that** I don't act on it.

Original acceptance stands (backlog.md B19: pre-flight load/memory/thermal
check, post-flight spread flagging). Imported from xsync's harness policy,
which is numeric rather than advisory:

- **MAD/median > 15% ⇒ the row is marked `noisy`.** A noisy row is reported,
  and can never gate, never be a baseline, and never be quoted as a
  comparison winner. xsync's rule is "noisy rows neither pass nor fail"
  (`../xsync/benches/README.md`); a row that merely *warns* still gets
  pasted into a README.
- The flag travels into JSON, CSV, the table, and the HTML report — same
  cell as the number, every format.
- xsync's cautionary example: a real fix (their T1.2b) measured at ratio
  0.128 → 0.867 on a host with load average 265 — correctly recorded, and
  correctly marked never-gate-able. Both halves matter.

### B26 — Bracketed controls and session drift · M

- [x] Landed — automatic control arms, session metadata, and voided-row
  propagation.

**As a** user running a long sweep
**I want** an identical control arm run first and last, and the session
stamped void when they disagree
**so that** slow machine drift can't silently poison whatever ran late.

Acceptance:

- Sweep sessions automatically schedule one designated config as the first
  and last arm; drift = ratio of the two medians.
- Past a stated threshold, every row in the session is stamped **voided**,
  in all output formats. Voiding is loud, not a footnote.
- The bracket pair and drift figure appear in the report header.
- Disabling brackets (`--no-bracket`, for quick runs) is recorded in the
  results — an unbracketed session says so.

Notes: this is the single highest-value import. xsync's brackets caught a
1.6× SSD write-cliff drift live, validated one platform's stream numbers
(99.77 s first, 98.51 s last — clean), and voided another's (18.13 s →
27.11 s, thermal — every conclusion between them worthless). Their first
Manga sweep, run without brackets, cost a full session plus its baselines
(`../xsync/backlogv4.md` 4.1). Compression sweeps at level 19 run long
enough to drift the same way.

### B34 — Failed runs are results · S

- [ ] Open — new, from xsync practice.

**As a** user reading a sweep table
**I want** a rep that failed to appear as a failure
**so that** a fast wrong answer can never look like a fast answer.

Acceptance:

- A rep that exits nonzero, is killed, or fails round-trip verification
  becomes a **failed row with the reason**, excluded from statistics; it is
  never silently dropped and never averaged in.
- A config whose reps all fail is reported **INVALID**, not omitted — an
  absent row reads as "not run", which is a different claim.
- Locked in by tests: a corrupt archive fed to the decompression direction
  and a child killed mid-rep both produce visible failure rows.

Notes: xsync once measured three *failed connects* as 2.2M files/s because
an unresolved hostname made the runs exit instantly (their 4.21), and their
harness invariants now read "report failures as results". B8 already marks
hash-mismatch rows INVALID; this story extends the guarantee to every way a
rep can die, and pins it with tests.

---

## E9 — Confounder control

### B18 — Page-cache control · M

- [ ] Open — carried from backlog.md E7.

Original acceptance stands (`--cache {warm,cold}`; refuse-and-explain when
eviction is unavailable, never silently relabel). Two additions from xsync's
experience, where this exact work sat blocked:

- Expect eviction to fail in real setups — xsync's `purge` died with
  `Operation not permitted` and unprivileged Linux hosts can't touch
  `drop_caches` (their T0.6). Refusal with the exact error is the designed
  path, not the exceptional one.
- Cold is a claim about state, not about having run a command — eviction is
  *verified* by B29's probe wherever the probe exists. On platforms with no
  eviction primitive at all (Windows), the honest cold strategy is a corpus
  larger than RAM, and the label says which strategy produced it.

### B29 — Residency measured, not trusted · M

- [ ] Open — new, from xsync backlogv4 4.36.

**As a** user comparing a cold number to a warm one
**I want** the corpus's actual page-cache residency recorded with each rep
**so that** "cold" is a measurement, not an assertion.

Acceptance:

- A bounded `mincore(2)` sample of the corpus's pages (Linux and macOS both
  have it), probed immediately before each rep, recorded as
  **percent-resident** in the per-rep JSON.
- Cache labels are *derived*: a rep labeled cold with residency above a
  stated threshold is relabeled, loudly.
- Probe cost is bounded, measured once, and excluded from the timed region.
- Where no probe exists, the label carries `inferred` — absence of evidence
  is recorded as such.

Notes: this inverts B18's problem. Eviction needs privileges xc may not
have; *measurement* needs none. xsync spent a cycle trusting `purge` and
`drop_caches` runs it could not verify before concluding the probe is the
primitive and eviction is the convenience.

### B27 — Device write budget and between-arm probe · M

- [ ] Open — new, from xsync backlogv4 4.1/4.38.

**As a** user sweeping levels on a large corpus
**I want** the sweep's total write volume estimated up front and budgeted
against the device
**so that** the benchmark doesn't degrade the drive it is measuring.

Acceptance:

- Estimated bytes written (reps × configs × expected archive size) is
  printed **before** the sweep starts, next to B6's run count and duration
  estimate, and recorded in the results.
- A declared budget — explicit flag, or derived from the scratch volume's
  capacity — causes the sweep to **refuse to start** past it, rather than
  warn afterwards.
- A between-arm write probe (bounded throughput check against the session's
  opening baseline) pauses the session on degradation past a threshold,
  and the pause is recorded.
- Cumulative bytes written travels in the session results.

Notes: a compression benchmark is a write workload wearing a lab coat.
xsync wrote 641 GiB to a 256 GB SSD in one session — 2.5× the drive — and
watched sustained writes fall from 913 to 615 MB/s, voiding every arm and
the baselines that ran last (`../xsync/backlogv4.md` 4.1). A second drive
had an SLC cliff that only B26-style brackets caught. An `xc bench` level
sweep on a multi-GiB corpus at 5 reps is the same physics.

---

## E10 — Trustworthy comparison

### B14 — Benchmark external binaries · L

- [~] In flight — `src/external.rs` (zstd, tar+zstd, 7zz, xz) and
  `RUSAGE_CHILDREN` accounting in `src/stats.rs` are in the working tree.

Full acceptance in backlog.md B14. Still open from that list: exact-version
detection with refusal when a tool is missing, printing the constructed
equivalent flags, the tool-overhead vs codec-difference distinction, and
recording the vendored libzstd version so "same codec" is checkable.

### B25 — An independent verification oracle · M

- [ ] Open — new, from xsync's harness design.

**As a** maintainer trusting the INVALID flag
**I want** round trips verified by a decoder that isn't xc
**so that** a symmetric bug can't verify itself.

Acceptance:

- Round-trip verification decodes with an external tool where the format
  allows (`bsdtar`/`tar`, `zstd -t`, `xz -t`, `7zz t`) in addition to xc's
  own path; a disagreement between xc-decode and external-decode is itself
  a reported result — arguably the most valuable one xc bench can produce.
- When no external tool is present, verification still runs but the row is
  labeled `self-verified` — a weaker claim, stated as such.
- The external tool's identity and version are recorded (overlaps B14's
  version detection; share the code).

Notes: xsync's bench crate deliberately **does not depend on the engine
crate** — "so the oracle can't reproduce an engine scanner bug"
(`../xsync/benches/Cargo.toml`). xc's B8 verification hashes source against
xc-decoded output: the same walk, the same entry ordering, the same path
normalization on both sides of the equals sign. A bug in any of those
passes verification today.

### B31 — Paired ratios as the cross-run currency · S

- [ ] Open — new, from xsync's gate policy.

**As a** user comparing today's numbers to last month's
**I want** comparisons expressed as ratios against a same-run reference arm
**so that** machine drift cancels instead of masquerading as a regression.

Acceptance:

- Every sweep designates a reference arm (default: `--zstd -3 -T0` on the
  same corpus); each row carries `ratio_to_reference` in JSON and the table.
- B15 baselines store and diff **ratios**, not absolute times; the docs
  state that absolute times are only comparable within one session.
- The reference arm is subject to the same rep/noise policy as every other
  arm — a noisy reference poisons every ratio and must void the comparison.

Notes: xsync's gate never compares absolute wall time across sessions —
only paired ratios against a same-run `rsync -a`, with environment and
corpus digest required to match (`../xsync/benches/src/gate.rs`). It is the
single policy that makes their cross-week numbers meaningful.

### B33 — Pin external corpora, detect drift · S

- [ ] Open — new, from xsync T0.1/T0.3.

**As a** user benchmarking against my own directory
**I want** the corpus fingerprinted and re-checked
**so that** results against a tree that changed mid-sweep are marked, not
averaged.

Acceptance:

- First use of an external corpus (`Corpus::external`, `src/corpus.rs:43`)
  records a manifest fingerprint — entry names, sizes, mtimes, plus a
  sampled content hash; built-in corpora already have this by construction
  (seeded, hash-asserted).
- The fingerprint is re-checked cheaply per rep; a mismatch marks affected
  rows **drifted** and they are excluded from statistics, per the failure
  policy in B34.
- The fingerprint travels in the environment block, so two results over
  "~/data" are comparable only when they were actually the same bytes.

Notes: xsync pins every real corpus by BLAKE3 manifest digest and re-checks
per repetition; a live source that changed under the sweep produces
`status: drifted`, never a silently wrong comparison.

---

## E11 — Regression tracking

### B30 — Build provenance guard · S

- [ ] Open — new, from xsync backlogv4 4.24 and the T7 postmortem.

**As a** developer comparing builds
**I want** dirty and stale binaries refused from comparisons
**so that** an A/B never runs A against A.

Acceptance:

- `build.rs` stamps `-dirty` onto `XC_GIT_SHA` when the working tree is
  modified (`git status --porcelain`); `build.rs:4-5` already re-runs on
  `.git/HEAD` and `.git/index`, so the stale-SHA half is covered.
- `--save-baseline` and gate runs **refuse** a dirty or `unknown`-SHA
  build; an explicit override flag exists and is recorded in the result.
- The environment block distinguishes "built from clean a1c45ce" from
  "built from a1c45ce plus uncommitted changes" — today they are
  indistinguishable (`src/environment.rs:53`).

Notes: xsync lost a full A/B to a stale orphan binary that produced
plausible numbers for both arms — four-day-old identical code — and now
asserts binary freshness before every session (`../xsync/TUNING-TASKS.md`).
`xc bench` running in-process narrows the window but a dirty tree is
invisible today, and B15 baselines make the gap consequential.

### B15 — Save and compare baselines · M

- [ ] Open — carried from backlog.md E6.

Original acceptance stands. Two imports from xsync's gate:

- Comparisons across mismatched environments (CPU model, codec library
  versions, dirty flag per B30, corpus fingerprint per B33) are **refused**,
  not warned about — xsync's gate proceeds only when schema, environment,
  session config, and corpus digest all match.
- Baselines store paired ratios per B31; the noise floor from B5's spread
  decides whether a delta is a change, and noisy rows can't be baselines
  at all (B19).

### B17 — CI regression gate · M

- [ ] Open — carried from backlog.md E6, scope corrected.

Original acceptance stands, with one honest addition: **xc has no CI of any
kind today** — no `.github/workflows` exists — so this story includes
bootstrapping a minimal build-and-test workflow before a bench job can ride
on it. The gate itself inherits the imported policy: paired ratios (B31),
noisy rows neither pass nor fail (B19), environment-mismatch refusal (B15),
thresholds set for large regressions only, with the shared-runner caveat
documented rather than implied.

---

## E12 — Attribution and explanation

### B22 — Explain the missing `-T0` speedup at level 19 · M

- [ ] Open — carried from backlog.md E7, **now unblocked**.

Everything this story was waiting for has landed: B1's CPU efficiency tells
apart "too few zstd jobs", "nbWorkers not reaching the encoder", and "serial
upstream stage" in one run; B24's large compressible corpus makes the run
mean something. Full acceptance in backlog.md. This remains the flagship
question — a possible correctness bug in the project's own reference
invocation — and it is now an afternoon's work, not a program.

### B28 — Standing OS counters · S

- [ ] Open — new, from xsync backlogv4 4.35.

**As a** developer attributing many-small-files cost
**I want** faults, context switches, and a syscall-rate proxy in `--stats`
**so that** kernel-side cost is visible without a profiler.

Acceptance:

- The `getrusage` call `src/stats.rs` already makes exposes minor/major
  faults and voluntary/involuntary context switches — report them.
- On Linux, `/proc/self/io` (`syscr`, `syscw`, `read_bytes`,
  `write_bytes`) is read at run end; per-entry rates are derived for
  archive runs so "syscalls per file" becomes a standing number.
- Absent counters are reported absent, never zero — macOS has no `syscr`
  equivalent, and the output must not pretend otherwise.
- Costs nothing measurable: two reads at process end.

Notes: xsync's biggest single win (25 → 14 syscalls per entry) required a
hand-written `LD_PRELOAD` interposer because macOS SIP blocks `dtruss`
(their T1.6). The lesson they filed afterwards: keep a cheap standing proxy
so the expensive tooling is needed for *attribution*, never for *detection*.
An `xc` create over a many-small corpus is the same per-entry-syscall
regime their sender was.

### B35 — LZMA2 threading granularity and worker lifecycle · M

- [x] Landed locally — bounded worker scheduling and reusable workers across
  non-solid entry batches are implemented; upstreaming remains.

**As a** user selecting `-T32` for LZMA2
**I want** parallelism to apply to the archive workload, with bounded and
joinable workers
**so that** a threaded setting does not silently behave like one core or
accumulate thread and memory overhead.

Findings to preserve:

- The local `lzma-rust2` patch now bounds in-flight work to two worker waves,
  makes `flush()` wait for all submitted results, and joins workers on pool
  destruction. These changes prevent unbounded retention and thread leakage,
  while the local `sevenz-rust2` scheduler reuses workers across batches of
  independent non-solid file blocks and restores output order before commit.

- `--threads 0` is resolved to `available_parallelism()` in `src/plan.rs`;
  the earlier interpretation that it selected the single-threaded LZMA2 path
  was wrong. The low observed CPU usage came from work granularity.
- `src/archive/sevenzip.rs` calls sevenz-rust2's non-solid
  `push_archive_entry()` once per file. Each entry gets a fresh LZMA2 worker
  pool, so a file smaller than the effective chunk size produces only one work
  unit. The 4 MiB `MT_CHUNK` is also clamped up to the LZMA2 dictionary size
  (8 MiB at level 5, 64 MiB at level 9).
- The shared lzma-rust2 `WorkPool` has an unbounded `VecDeque`, while
  `Lzma2WriterMt::write()` dispatches without waiting for capacity. A fast
  producer can retain input chunks and out-of-order results until memory is
  exhausted.
- `WorkPool::Drop` signals shutdown but drops `JoinHandle`s without joining.
  Per-entry pool construction therefore creates avoidable thread churn and
  allows workers to outlive the encoder temporarily. The freya run reached 58
  process threads while reporting only about one active CPU core.
- `Lzma2WriterMt::flush()` drains only immediately available results rather
  than waiting for all dispatched work. The current sevenz-rust2 finish path
  subsequently waits, but the public writer contract is still weaker than the
  usual blocking `flush` expectation.

Acceptance:

- Add a bounded in-flight-work policy and tests proving memory remains bounded
  on a large single stream.
- Reuse a worker pool across archive batches, or deliberately batch entries
  into solid blocks with an explicit random-access/compression tradeoff. A
  threaded setting must be visible in CPU efficiency on a corpus with enough
  independent work.
- Shut down and join all workers deterministically; add cancellation/error-path
  tests.
- Make `flush()` wait for all work submitted before the call, or document and
  test a clearly different asynchronous contract.
- Add an integration test that records effective worker activity rather than
  only asserting that a multithreaded constructor succeeds.

XZ investigation: the raw/tar.xz path does **not** use sevenz-rust2 or this
Rust work pool. `src/codec/xz.rs` creates one liblzma `MtStreamBuilder` per
stream and passes the resolved thread count to it. liblzma splits the stream
into independent XZ blocks (default block size is 3× the dictionary or 1 MiB,
whichever is larger), so it can use multiple cores when the stream is large
enough. The sevenz per-file granularity and worker-lifecycle findings do not
directly apply, but XZ still needs a large-stream utilization test and explicit
block-size/memory measurements; small streams are expected to use fewer workers.
The XZ adapter also falls back to `XzEncoder::new()` after an `MtStreamBuilder`
failure and emits only a stderr warning, while the benchmark row still records
the requested thread count. That fallback should become machine-readable so a
single-threaded result cannot be mistaken for an MT result.

### B20 — Documented methodology · S

- [ ] Open — carried from backlog.md E7, scope widened.

Original acceptance stands (`docs/benchmarking.md`, `xc bench --explain`,
every limitation listed honestly). Additions: the imported policies are part
of the methodology — the 15% noisy rule and what noisy forbids (B19), why
brackets exist and what voided means (B26), why comparisons are paired
ratios (B31), what percent-resident means and how labels derive from it
(B29), the write-budget rationale (B27), and what `self-verified` admits
(B25) — with pointers to the xsync documents where each rule was paid for.

---

## Suggested order

**Slice 1 — make the existing numbers trustworthy:** B19, B26, B34, B30
Nothing new is measured; every number already produced gains a flag that
says whether to believe it. B30 is an hour of `build.rs` work that prevents
the worst silent error in the backlog.

**Slice 2 — answer the flagship:** B22
Unblocked, high-value, and it exercises Slice 1's flags on a real question.

**Slice 3 — the confounders:** B18, B29, B27
Cold numbers that are actually cold, on a drive that is actually healthy.

**Slice 4 — comparison you can defend:** B14 (finish), B25, B31, B33
The external-comparison table, verified by a decoder that isn't xc, in a
currency that survives across sessions.

**Slice 5 — durability:** B15, B17, B28, B20
Baselines, the gate, the standing counters, and the write-up. B20 is
deliberately last: it documents what shipped, not what was intended.

---

## Cross-cutting rules

- **Flags live in the cell, in every format.** `noisy`, `voided`, `drifted`,
  `INVALID`, `self-verified`, `inferred` appear next to the number in the
  table, JSON, CSV, and HTML alike. A caveat that only appears on the
  terminal is a caveat that gets lost. (Extends backlog.md's version of this
  rule with the new vocabulary.)
- **Refusal beats relabeling.** When a control can't be established —
  eviction unavailable, budget exceeded, environment mismatched, tool
  missing — the run refuses with the reason. Silently downgrading the claim
  is how xsync's early warm numbers got labeled cold.
- **Policies are numbers.** 15% dispersion, the bracket-drift threshold, the
  residency threshold, the write budget: each is a stated constant in one
  place, recorded into results, and changing one is a schema-visible event.
- **Benchmark mode still never inherits create-mode's destructive paths**,
  and instrumentation still costs nothing when off — both rules carried
  unchanged from backlog.md.
