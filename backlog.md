# xc — open backlog

Unfinished work only, mined from `legacy/` after the move into the `xcalibur`
suite. Items a newer document marks done or supersedes are dropped. Citations
point at the legacy file and story ID (or line number) that still owns the
detail; the legacy files remain the long-form record.

Precedence when documents disagree: **SHIP-BACKLOG** and **WINDOWS-BACKLOG**
(both 2026-09-02..05) > **backlogv3** > backlogv2 > backlog/plan.
Cross-project ideas live in [integration.md](integration.md), not here.

---

## Status snapshot

- **Branch.** `xcalibur`, cut from `u1-progress` at `bf7b27d` ("Snapshot
  in-flight u1-progress work"). Working tree clean except `Cargo.toml` and the
  `legacy/` renames. **No git remote** — the single biggest blocker
  (`legacy/SHIP-BACKLOG.md:139`, `:1795`).
- **Perf baseline** (2026-09-01 macOS table, corrected by the 2026-09-02 Linux
  re-measure on `freya`): bulk pack **0.95×** `tar | zstd` at the shipped
  default (L11, `-T0`) but **1.23×** slower at level 3; metadata-heavy pack
  **1.27×** slower on Linux (the old "2.0× faster" macOS figure is retracted);
  unpack **2.00× on CPU**, ~2.4× wall. User time is at or below the system
  tools' on every row — **the gap is always system time**
  (`legacy/SHIP-BACKLOG.md:16-99`, `:1895-1935`).
- **Ship gate cannot pass as written.** Two of its three perf targets were
  written against numbers since retracted or never reachable. A proposed
  restatement exists at `legacy/SHIP-BACKLOG.md:1925-1941` and is **explicitly
  not applied — it needs a maintainer decision.** Gates 2, 4, 5 are closed.
- **Windows.** Never successfully compiled for Windows. A `windows-latest`
  MSVC lane now exists in `.github/workflows/ci.yml:71-99` (W1's deliverable,
  written) but has **never executed**, because there is no remote. A first
  layer of the port is committed (`Cargo.toml` target-split, `stats.rs`
  `GetProcessTimes`, `sparse.rs`/`links.rs`/`environment.rs` arms) and none of
  it has been compiled (`legacy/WINDOWS-BACKLOG.md:80-101`). All 19 W stories
  are open.
- **Tests.** 44 integration files, 424 `#[test]` in `tests/`, 174 in `src/`
  (~598 total). 7 test files are crate-level `#![cfg(unix)]`
  (`legacy/WINDOWS-BACKLOG.md` W2).

---

## 1. Blocking / cross-cutting

- **No git remote.** CI has never run; the scratch-clone build that closes S13
  is unproven, and every downstream project's CI is blocked on it.
  (`legacy/SHIP-BACKLOG.md:139`, ship gate item 1 at `:1897`)
- **Ship gate needs restating and accepting.** Decide on the proposed perf
  targets or write new ones. (`legacy/SHIP-BACKLOG.md:1925-1941`)
- **Cross-cutting rules still binding:** every perf item states its measurement
  command and target ratio; no perf change may weaken A1–A4 (conflict policy,
  transactional extraction, validate-before-materialize, race-resistant
  writes); re-measure the baseline table after each slice.
  (`legacy/SHIP-BACKLOG.md:1957`)

## 2. Performance vs system tools

- **S24 — close the rest of the restore gap · P1 · M · partly done.** One
  acceptance row unmet: restore within 50% of `zstd -dc | tar x`; currently
  2.4× wall / 2.0× CPU vs GNU tar. Author's verdict: "nothing cheap is left" —
  the remainder is writes (~40%), the A2 `linkat`/`unlinkat` (~13%), and 95k
  real `mkdir`s. (`legacy/SHIP-BACKLOG.md:593`, `:937`)
- **Level-3 bulk pack is 1.23× slower.** The serial producer is the whole
  runtime when the codec is cheap; S7 decided the producer stays serial, so
  this is a stated trade rather than a bug — but it is why gate 3 misses.
  (`legacy/SHIP-BACKLOG.md:1026` S7, `:1930`)
- **Streaming pack's S3 fix is unmeasured.** The one-`lstat`-per-entry fix
  landed and output is byte-identical, but the macOS timings were noise. Needs
  re-measuring on `freya` under `strace` before any speed claim attaches.
  (`legacy/SHIP-BACKLOG.md:446`)
- **S17 — choose a thread count worth paying for (`tar.zst`) · P1 · M.**
  Justify or cap the `--threads 0` default (L11 on `models` costs ~11× CPU for
  1.3× wall); `--explain` must report the resolved worker count and why.
  Blocked on S20. (`legacy/SHIP-BACKLOG.md:1257`)
- **`balanced` peak RSS is 377 MB**, 3× the level-3 figure, set by zstd window
  × 10 workers. Filed as a follow-up, never turned into a story: cap workers by
  available memory rather than core count. (`legacy/SHIP-BACKLOG.md:74`)
- **S18's ratio gate is not met at the default block size.** `split` grows
  +3.541% at 32 threads (+0.831% at 96 MiB blocks). Left as a visible trade in
  `--explain`, with S19 as the intended automatic catch.
  (`legacy/SHIP-BACKLOG.md:1358`)

## 3. Benchmark harness

All from `legacy/BENCHMARKS-BACKLOG.md`; 14 open, ordered by that file's own
suggested sequence at line 485. Discipline is imported from xsync's harness —
see [integration.md](integration.md).

- **B19 · M · :72** — noise detection; noisy rows neither pass nor fail.
- **B34 · S · :124** — a failed rep surfaces as a failure, not as a fast row.
- **B30 · S · :313** — build provenance guard; never run A against stale A.
- **B22 · M · :368** — explain the missing `-T0` speedup at level 19. The
  flagship open question; now unblocked.
- **B18 · M · :152** — page-cache control (carried from `backlog.md` E7).
- **B29 · M · :169** — measure page-cache residency per rep, don't trust it.
- **B27 · M · :193** — estimate the sweep's write volume and budget it against
  the device; probe between arms.
- **B14 · L · :224 · in flight** — benchmark external binaries. Finish it.
- **B25 · M · :236** — an independent verification oracle, so a symmetric bug
  cannot self-verify a round trip.
- **B31 · S · :262** — paired ratios vs a same-run reference arm, so machine
  drift cancels.
- **B33 · S · :284** — pin external corpora by fingerprint, detect drift.
- **B15 · M · :338** — save and compare baselines.
- **B17 · M · :352** — CI regression gate.
- **B28 · S · :379** — standing OS counters (faults, ctx switches, syscall
  rate) in `--stats`.
- **B20 · S · :473** — documented methodology. Deliberately last.
- **S19 — make the ratio gate automatic · P2 · M.** `xc bench` compares each
  config's size against the `--threads 1` reference and fails past a flagged
  1%; bakes in the like-for-like rules (`--format=ustar --no-xattrs -n`,
  sorted). Runs in CI and on `freya`. (`legacy/SHIP-BACKLOG.md:1385`)
- **S20 — publish the thread/ratio/time curves · P2 · S.** Per-codec tables
  over 1/2/4/8/16/32 threads (wall, CPU, RSS, size, ratio delta), the
  diminishing-returns point, and where memory (xz) rather than CPU is the
  limit. S17 is blocked on this. (`legacy/SHIP-BACKLOG.md:1407`)

## 4. Formats and codecs

- **S26 — three suffix tables, and they drift · P2 · S.** Collapse
  `format::Format::from_path`, `profile::Format::from_suffix`, and
  `profile_format_from_path` in `main.rs` into one, with a test asserting both
  surfaces agree. Today `xc pack --output book.cbz` writes a raw zstd stream.
  (`legacy/SHIP-BACKLOG.md:1427`)
- **`.tgz`/`.txz` are missing from the pack suffix table**, so `--output x.tgz`
  writes zstd bytes — and U16's tar translator emits exactly that command as
  its suggested fix for `-czf`. Fold into S26.
  (`legacy/backlogv3.md:1402+`)
- **S27 — read ISO 9660 images · P3 · L.** Not started deliberately; needs an
  ISO 9660 + Rock Ridge + Joliet reader written from scratch (no usable crate),
  plus `hdiutil`/`xorriso` fixtures compared against `7z x`. Re-size before
  starting. (`legacy/SHIP-BACKLOG.md:1458`)
- **A21 encrypted archives · A22 read-only compat formats · A23 multi-volume.**
  Open, uncovered by any newer doc. (`legacy/backlogv2.md:724`, `:753`, `:808`)
- **RAR truncation is not detected.** The `unrar-ng` API does not expose it;
  pinned by the test `rar_corruption_is_caught_but_truncation_is_not`.
  (`legacy/backlogv2.md:800`)

## 5. CLI surface

- **U15 — suggested commands are copyable · P0 · S.** One `shell_quote` for
  every suggestion; `xc pack 'my photos/'` currently suggests an unquoted
  command that fails. (`legacy/backlogv3.md:960`)
- **U16 — a typo is a typo, not a pack · P0 · S.** A non-subcommand first
  positional that does not exist on disk and is within edit distance 2 of a job
  name should say "did you mean unpack", not ENOENT.
  (`legacy/backlogv3.md:1011`)
- **S25 — the two CLI surfaces disagree about `--threads` · P2 · S.** The
  classic surface (`plan::Job::from_cli`) bypasses `profile::resolve`, so
  `xc --gzip -T4` silently ignores the count while `xc pack --threads 4` exits
  1. Unify resolution and test each rule on both surfaces.
  (`legacy/SHIP-BACKLOG.md:1500`)
- **`--level` rules diverge the same way**: `pack --output l.tar --level 5`
  refuses where the classic surface writes. (`legacy/backlogv3.md:1402+`)
- **Entry counts disagree across pack/check/unpack** for the same `--manifest`
  archive; `restored N of M`'s denominator counts the root the smart strip
  drops, so `M of M` is unreachable.
- **Smart destination misses** when a single top-level directory has no
  directory *member*, and root-level junk defeats it even under `--no-junk`.
- **Shell completions are broken and untested.** zsh passes literal strings to
  `_describe`; fish keeps only its last job; neither is executed by any test.
- **A26 — atomic add/replace/delete in an existing archive · open.**
  (`legacy/backlogv2.md:886`)

## 6. Progress and output

- **U5 — one progress renderer, four modes · P1 · M · partly done.** Remaining:
  honor width down to 40 columns (nothing shrinks the bar first); ASCII
  fallback for non-UTF-8 locales; route warnings and `-v` above the bar on
  every path (several `eprintln!` straight to stderr); the `plain` line still
  ships without its rate term. (`legacy/backlogv3.md:437`, `:481-500`)
- **U1's cost gate was missed.** Target ≤2% wall-clock cost with the bar on;
  actual 27.7%, cut to 5.2% by rate-limiting the redraw. Still over.
  (`legacy/backlogv3.md:187`, `:214`)
- **Progress is only wired into `create_streaming`.** `--manifest`,
  `--format zip`, `--format 7z`, and raw single-file packs get no percentage,
  ETA, or file counter. (`legacy/backlogv3.md:1402+`)
- **7z/zip/rar unpack builds two progress objects on one stderr**; the outer
  bar sits frozen at 0% while per-member `inc(1)` reports member-count as
  bytes. 7z extract ignores `--progress` entirely.
- **stdin archives are never measured** (`0 B` forever); `plain`'s "every 5 s"
  cadence never fires on an unknown total; `xc cat` has no `--progress`/`-q`.
- **Names reach the terminal unescaped** from the default `list` format, from
  preview conflict lines, and from `Error::UnsafePath`.

## 7. Windows port

Nothing here has been compiled. Slices are the file's own delivery order
(`legacy/WINDOWS-BACKLOG.md:848`). All citations are that file.

**Slice 1 — find out how bad it is.** Expected to reorder the rest.
- **W1 · P0 · M · :167** — a Windows CI lane that builds `xc`. The lane is
  written (`.github/workflows/ci.yml:71-99`); it has never run. Its real output
  is the still-unseen list of Rust errors.
- **W2 · P0 · M · :206** — `cargo test` green on Windows with an explicit,
  justified skip list (7 files are crate-level `#![cfg(unix)]`).

**Slice 2 — the first session stops being embarrassing.**
- **W4 · P0 · S · :291** — an ordinary Linux `tar.zst` restores without a
  `SCHILY.xattr.*` warning storm and an exit 2.
- **W14 · P0 · S · :676** — the progress bar renders; `term_is_dumb()` treats
  an unset `TERM` as dumb, so it never appears.
- **W15 · P0 · S · :708** — the prompt has a console to read from; the
  `/dev/tty` open always fails, so every `confirm()` returns false.

**Slice 3 — names and safety.**
- **W8 · P0 · M · :440** — refuse names Windows cannot create before writing
  any: illegal chars, control bytes, trailing dot/space, ADS shapes.
- **W11 · P0 · L · :562** — atomic staged commit on Windows; `fs::rename`
  silently overwrites, so Windows needs its own no-replace install.
- **W12 · P0 · M · :604** — Ctrl-C actually removes the temp it claims to; the
  handler cannot delete a file a worker holds open, yet reports success.
- **W9 · P1 · M · :495** — long paths; no `MAX_PATH`/`\\?\` handling anywhere,
  and staging adds depth on top of the destination.

**Slice 4 — fidelity, stated.**
- **W5 · P1 · M · :327** — mode bits; restore side is `let _ = policy;`. Map
  the read-only bit, report the rest as unreproduced.
- **W6 · P1 · M · :360** — hard links are never written, symlinks need
  Developer Mode. Fail clearly instead of being quietly lossy.
- **W7 · P1 · M · :407** — a three-way round-trip fixture matrix; makes W4–W6
  into contracts.
- **W18 · P1 · S · :796** — a COMPATIBILITY matrix stating every degradation.

**Slice 5 — shipping.**
- **W17 · P1 · M · :772** — Windows release artifacts and an install route.
- **W16 · P1 · M · :736** — copyable commands and completions for the shells
  Windows has; `quote_windows` has zero round-trip coverage.
- **W3 · P1 · M · :240** — interrupt tests without SIGINT; `tests/interrupt.rs`
  is 583 lines of `raise_int()`. Pins W12.
- **W13 · P2 · S · :642** — name `ERROR_SHARING_VIOLATION` (32) and
  `LOCK_VIOLATION` (33) instead of printing `os error 32`.
- **W10 · P2 · M · :527** — non-UTF-8 member names stop being silently mangled;
  five copies of `path_from_bytes` convert lossily off Unix.
- **W19 · P2 · S · :825** — `rar` on MSVC, or state the Windows build has none.

**Post-Windows depth** (`:888`): `FSCTL_QUERY_ALLOCATED_RANGES` sparse
detection; NTFS ADS and ACLs as a stored metadata class; revisit hard-link
folding when `windows_by_handle` stabilizes.

## 8. Packaging, release, CI

- **S12 — wire up the release artifacts · P3 · M.** Tagged builds publishing
  macOS arm64/x86_64 and Linux x86_64/arm64 with checksums, `xc --version`
  reporting tag and commit, install docs for the man page and completions, and
  a `CHANGELOG.md`. Non-blocking for the gate. Add the Windows target from W17.
  (`legacy/SHIP-BACKLOG.md:1876`)
- **S13's last acceptance row is unproven.** CI must do the scratch-clone
  build; it never has. (`legacy/SHIP-BACKLOG.md:102`, `:139`)
- **S14 — keep the `lzma-rust2` fork minimal · settled, standing.** Re-apply
  `vendor/lzma-rust2.patch` on each upstream release.
  (`legacy/SHIP-BACKLOG.md:141`)
- **A31 — auditable releases.** (`legacy/backlogv2.md:1164`)

## 9. Tests

- **S21's syscall-count assertion is not done.** Currently hand-measured with
  `strace` on a fixed fixture; needs a Linux-only test path.
  (`legacy/SHIP-BACKLOG.md:402`)
- **U3's "no unqualified ratio" assertion cannot fail** — it accepts any digits
  before a `%`, so the `(60.0%)` frame it forbids would pass.
  (`legacy/backlogv3.md:1387+`)
- **The unknown-total progress test proves nothing** — it runs a local
  sub-second pack with no stdin and no `--progress`.
  (`legacy/backlogv3.md:1387+`)
- **The 50-column snapshots assert only the width-independent receipt line.**
  (`legacy/backlogv3.md:1387+`)
- **A28 — property and fuzz testing · A29 — recovery matrix · A30 —
  conformance matrix.** All open.
  (`legacy/backlogv2.md:1113`, `:1130`, `:1148`)

## 10. Docs

- **U20 — the ten-minute script runs in CI · P1 · M.** `docs/first-ten-minutes.md`
  generated from pty-captured frames, README opening with three captured
  blocks, `documentation.rs` asserting every command and claim. Depends on
  U1–U6, U8, U9, U15, U16. (`legacy/backlogv3.md:1445`)
- **U21 — side-by-side with tar, honestly · P1 · S.** `docs/tar-migration.md`
  gains a captured-stderr "what you see" column and an honest list of what xc
  does worse (`tar -O` until U11, incrementals, header rewriting, slow
  `check`). Depends on U20. (`legacy/backlogv3.md:1467`)
- **U22 — run the usability protocol with the new tasks · P1 · M.** Add tasks
  6–8 (progress/ETA, interrupt leftovers, restoring a `tar -cf x.tar .`
  archive), reword task 4 for U9, run with ≥10 non-contributors, re-measure the
  A47 80% gate. Depends on U20. (`legacy/backlogv3.md:1485`)
- **Stale `legacy/` pointers in source comments.** `src/codec/xz.rs:30,50,58`
  and `src/main.rs:1026` cite `SHIP-BACKLOG.md`; `src/argv.rs:3`,
  `src/codec/mod.rs:36`, `src/archive/sevenzip.rs:1`, and `scripts/bench.py:8`
  cite `plan.md`. All now live under `legacy/`. Comments only — nothing breaks
  — but the paths are wrong. (`Cargo.toml:111` was already updated.)

## 11. Deferred by design (do not re-file)

- **A33–A38 backup workflows** — named backups, live capture, incrementals,
  retention, catalog, verification drills. The largest uncovered block; no
  newer doc touches it. (`legacy/backlogv2.md:919-1029`)
- **A39 remote destinations · A40 content-addressed dedup · A25 signed
  manifests.** (`legacy/backlogv2.md:1050`, `:1072`, `:861`)
- **Parallel source walk is rejected**, not deferred: it would reorder entries
  and break reproducibility "for little gain". (`legacy/plan.md:273-276`)
- **Non-goals that stay non-goals:** TUI/GUI/file browser; colour beyond the
  spinner and bar; telemetry of any kind, even opt-in; emulating tar's option
  language beyond U16's ten clusters; guessing pack-vs-unpack for a lone
  argument; any default that changes an archive's bytes.
  (`legacy/backlogv3.md:1594`)
- **Windows non-goals:** WSL; POSIX perms/ownership/ACL mapping beyond W5's
  read-only bit; storing Windows-native metadata in the archive; 8.3 aliasing;
  pre-VT `cmd.exe`; cross-compiling from Linux/macOS; making Windows fast.
  (`legacy/WINDOWS-BACKLOG.md:917`)
- **`legacy/backlog.md` is fully superseded** by `BENCHMARKS-BACKLOG.md`;
  `legacy/plan.md` is a design spec. Neither holds unique open work.
