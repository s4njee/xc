# xc — suite integration

Work that touches another project in the `xcalibur` superproject
(`xcalibur/{xsync, xc, excalibur, xebra, xstat}`). Kept separate from
[backlog.md](backlog.md), which is xc's own unfinished work.

Two facts explain most of what follows. **`legacy/` barely knows the suite
exists**: the only sibling named in xc's markdown is xsync, only in
`legacy/BENCHMARKS-BACKLOG.md`, and only as a source of *methodology*. xebra is
named nowhere in the docs and everywhere in the code; xstat, excalibur, and the
suite name appear in neither — so most items below are proposals from
`../ROADMAP.md`, not existing xc stories. And **the seams already exist in
code; none is written down as a contract** — `src/lib.rs:9-17` is the closest
thing to a stability statement xc has.

---

## xsync

**Byte-compatibility with `xs --pack`.**
What: anything `xs --pack` writes (tar+zstd, written directly, no xc
dependency) must pass `xc check` and round-trip through `xc unpack`.
Why: it is the only contract holding the two archivers together, and it is
currently maintained by coincidence rather than by test.
State: **planned, untested, unwritten.** Not recorded anywhere in xc's docs;
the proposal is `../ROADMAP.md` §2 (contracts table) and §3 Phase 2. The test
belongs in the superproject because it needs both binaries.

**Align the `zstd` crate version.**
What: xc pins `zstd = "0.13.3"` with the non-default `zstdmt` feature, so `-T0`
can set `nbWorkers`; libzstd is vendored through `zstd-sys` with no pkg-config
(`Cargo.toml:41`, `:8-9`). xsync pins its own.
Why: divergent libzstd versions are the most direct threat to the
byte-compatibility contract above. `legacy/BENCHMARKS-BACKLOG.md:231-232`
already says the vendored libzstd version must be recorded so "same codec" is
checkable at all.
State: **proposed** (`../ROADMAP.md` Phase 3). Not filed as an xc story.

**A `codec` crate or feature without engine baggage.**
What: expose `src/codec/{mod,zstd,xz,gzip,bzip2,lz4}.rs` as something xsync can
depend on — the roadmap names `xc::codec::EncodeWriter` as the streaming seam.
Why: xsync explicitly declined to depend on `xc::engine` — path-based,
single-job, incompatible with xsync's random-access `Sink` trait — while
identifying the codec layer as the right size of dependency.
State: **proposed, sequenced behind the library-API doc** (`../ROADMAP.md`
Phase 2). Caveat: xc's own docs never frame `codec` as a module boundary — the
~45 hits in `legacy/` almost all mean "the compression algorithm", and the only
structural mentions are `legacy/BENCHMARKS-BACKLOG.md:459` and
`src/engine/README.md:17-19` (codec worker pools are internal to one job). The
seam is real in the code and absent from the prose.

**Import the rest of xsync's benchmark discipline.**
What: xc's whole benchmark backlog is an explicit import. Nine of its fourteen
open stories are marked "new, from xsync practice", each citing the xsync
document where the lesson was paid for: `../xsync/backlogv4.md`,
`../xsync/TUNING-TASKS.md`, `../xsync/benches/README.md`,
`../xsync/BENCHMARKv2.md` (`legacy/BENCHMARKS-BACKLOG.md:31-33`).
Why: xsync ran the measurement cycles first and voided sessions to learn each
rule — noise gates (`:80-86`), confidence brackets ("the single highest-value
import", `:114`), cache-eviction reality (`:155-158`, `purge` died in real
setups), 641 GiB written to a 256 GB SSD in one session (`:214`), a full A/B
lost to a stale orphan binary (`:330-332`).
State: **open**, tracked as B18/B19/B25/B27/B28/B29/B30/B31/B33 in
[backlog.md](backlog.md) §3. One place xc is ahead: it has deterministic
seeded corpora where xsync has only filed the twins (`:44`).
Related deliberate difference: xsync's bench crate does not depend on its
engine crate (`../xsync/benches/Cargo.toml`); xc's B8 hashes the source
instead, which keeps a benchmark honest about which binary it measured
(`:253-255`).

**Shared walker (`walkdir` vs `ignore::WalkParallel`).**
See [xstat](#xstat) — the decision is xstat's, but xc's side is that
`walkdir 2.5.0` does the source traversal (`legacy/plan.md:290`) and the two
remaining `statx` calls in the pack path *are* the walk
(`legacy/SHIP-BACKLOG.md:369`).

---

## xebra

**Write `docs/library-api.md`.**
What: name the public surface xebra relies on —
`engine::{create, extract, test, info, list, estimate, free_space}` — with a
`#[deprecated]` policy and a rule that any public-API change gets a CHANGELOG
entry.
Why: xebra links xc in-process via a path dependency (`../../xc`) and calls
these directly. `src/lib.rs:14-17` already declares `engine` the "GUI-facing
API … the surface the xebra desktop app links" and says "new embedders should
use `engine` and nothing else", with the counterpart at `:9-13` that every
other `pub` module is "the CLI's own machinery … not a stability promise".
That is the right split, stated in a doc comment rather than a contract.
State: **proposed** (`../ROADMAP.md` §3 Phase 2). Nothing in `legacy/`
discusses xc's library stability at all — no `semver`, `pub use`, or
`stable API` hits in any doc. xc exposes 26 public modules with **no `pub use`
re-exports** (`src/lib.rs:48-73`), so the "use `engine` and nothing else" rule
is currently unenforced by the type system.

**Get a git remote so xebra CI can pass.**
What: create `github.com/s4njee/xc`, push, and fix the placeholder `owner/xc`
checkout in xebra's `check.yml` and `windows.yml`.
Why: xebra's workflows check out a repository that does not exist, so its CI
cannot pass. xc's own CI has also never executed for the same reason —
`legacy/SHIP-BACKLOG.md:139` and `:1795-1798` both say so plainly ("this
repository has no remote, so the first push is the first real run").
State: **open, and it is the suite's first blocking item**
(`../ROADMAP.md` §4 step 1).

**Windows CI as the gate for xebra's NSIS lane.**
What: get xc green on `windows-latest` before xebra's Windows installer lane
means anything.
Why: xebra is Windows-first and bundles xc in-process. `.github/workflows/ci.yml:58`
states the dependency directly: "Windows is a first-class target: xebra links
xc as its engine and ships Windows first." The MSVC lane already exists at
`ci.yml:71-99` and has never run.
State: **written, unexecuted.** All 19 W stories open — see
[backlog.md](backlog.md) §7. `../ROADMAP.md` Phase 4 calls this "the single
largest gap in the suite".

**Engine details xebra already depends on** — all API promises living in
comments, which the library-API doc should absorb:
- `src/engine/capabilities.rs:61` — the extension suffix is marked "Stable:
  xebra's IPC uses it as the key".
- `src/engine/capabilities.rs:273`, `:345` — `tar.zst` is both xc's and xebra's
  default and must stay first and writable in the capability table.
- `src/engine/README.md:3-4` — the reentrancy verdict is **serialise engine
  jobs one at a time**, which "clamps xebra's job concurrency" (story E5-S1;
  E15-S2 lifts the clamp). Lifting it changes what xebra may run concurrently.
- `tests/engine.rs:1` — "The `xc::engine` API, exercised the way xebra will use
  it." The closest thing to a consumer contract test today, and it lives in the
  provider.

**Pin by SHA or track `main`?** Open question (`../ROADMAP.md` §5). xc is at
`version = "0.1.0"` (`Cargo.toml:2-5`); the roadmap floats tracking `main`
until 0.2.

---

## xstat

**The shared-walker gate.**
What: xstat's harness decides whether a shared filesystem-walk engine should
replace xc's `walkdir` and xsync's `ignore::WalkParallel`. No library code
until the benchmark shows a measured win over **both**.
Why: the walk is xc's remaining per-entry syscall cost — the two surviving
`statx` calls in the pack path are `walkdir` plus the snapshot
(`legacy/SHIP-BACKLOG.md:369`).
State: **gated, and xc's own docs argue against half of it.**
`legacy/plan.md:273-276` rejects a parallel walker outright — it "would reorder
entries and break reproducibility for little gain" — and keeps the tar walk
single-threaded feeding the encoder. `WalkParallel` and `ignore::` appear
nowhere in xc's docs. A parallel walker proposal has to answer the
reproducibility objection, not just the throughput one. Either outcome is fine;
`../ROADMAP.md` Phase 5 insists leaving it undecided is not — if the walker
loses, archive xstat's results into `xc/docs`.

**Corpora.**
What: move the corpus *manifests* to a root `corpora/`, bytes out of git.
Why: xc carries `corpora/{cb7,large1gb,models,split}` (gitignored per
`legacy/SHIP-BACKLOG.md:119`), xsync carries its own, xstat carries
`manifests/`. Three copies in three submodules is what makes a recursive clone
painful; `legacy/backlog.md:286` already argues repo size against vendoring one.
State: **proposed** (`../ROADMAP.md` Phase 3). The xc-side prerequisite is
**B33** — pin external corpora by fingerprint, detect drift
(`legacy/BENCHMARKS-BACKLOG.md:284-303`); `Corpus::external` is at
`src/corpus.rs:43`, xsync already pins every real corpus by BLAKE3 manifest
digest (`:303`), and a gate comparison is only admitted when the corpus digest
matches (`:271`, `:343-345`).

---

## excalibur

No direct seam. excalibur fronts xsync, not xc, and neither project names the
other anywhere in this repository. Three indirect couplings:

- **Toolchain parity.** xc pins `rustc 1.98.0` deliberately, for stable
  `-D warnings`. `../ROADMAP.md` Phase 0 aligns xsync, excalibur, and xstat to
  it so one toolchain builds the suite.
- **`deny.toml`.** excalibur is the only project with one; the roadmap seeds a
  root `deny.toml` from it and runs `cargo deny check` in every submodule. xc's
  entry is the vendored `unrar` — see below.
- **GUI conventions.** Both GUIs independently arrived at the same shape
  (Tauri-free engine crate, headless CLI, thin `src-tauri`). xc's
  `src/engine` + `src/main.rs` split is the same discipline one layer down.
  `../ROADMAP.md` Phase 5 writes the conventions down before any shared crate.

---

## suite-wide

**License: the vendored non-OSS `unrar` sources.**
What: decide how xc's `rar` feature affects the suite's license story before
the first suite tag.
Why: `legacy/THIRD-PARTY-LICENSES.md:3-29` — the RARLAB sources are bundled
only under the `rar` feature, vendored via `unrar-ng`, and are **not open
source**; UnRAR licence clause 2 is reproduced verbatim at `:18-25` (may not be
used to re-create RAR *compression*), full text at `vendor/unrar/license.txt`.
Everything else is permissive (`:34`). `Cargo.toml:43-47` encodes the
mitigation — RAR is default-on but optional so "a packager who cannot ship
non-free code can build with `--no-default-features`"; `README.md:543-546`
states RAR stays read-only permanently.
State: **stated in xc, undecided at the suite level.** The roadmap pairs it
with excalibur's GPLv3 `pavao` as the two `deny.toml` entries to settle
explicitly (`../ROADMAP.md` Phase 1, §5). Second order: the same vendored C++
breaks the Windows cross-build (`legacy/WINDOWS-BACKLOG.md:43-47`, `:831-832`),
with `--no-default-features` as the fallback lane and W19 as the story.

**The other vendored fork: `lzma-rust2`.**
The only `[patch.crates-io]` entry (`Cargo.toml:80-84`), carried for B35
backpressure. It matters to the suite because `[patch.crates-io]` does not
compose across workspaces — one of the reasons `../ROADMAP.md` §2.1 refuses a
root Cargo workspace — and any future `xc-codec` crate for xsync inherits it.
State: **settled and standing.** S14 keeps the fork minimal and re-applies
`vendor/lzma-rust2.patch` on each upstream release
(`legacy/SHIP-BACKLOG.md:141-182`); S13 committed it, pruned 441 MB → 1.8 MB,
with provenance in `vendor/README.md` (`:109-119`). `sevenz-rust2` is **no
longer forked** — the scheduler moved to `src/archive/sevenz_pool.rs` on
upstream's public `prepare_block`.

**Release train.** Copy xsync's tag-gated `release.yml` (with its "tag matches
Cargo.toml version" gate and attestations) into xc. **Proposed**
(`../ROADMAP.md` Phase 4). xc's own version is **S12**, P3 and non-blocking
(`legacy/SHIP-BACKLOG.md:1876`), and it names no Windows target — W17 supplies
that.

**Path dependencies are what make the layout work.**
`xebra/src-tauri → ../../xc` and `excalibur → ../../../xsync/crates/xsync-client`
resolve to the same places under `xcalibur/` as under `~/projects/`, so a
standalone clone of either GUI cannot build without its sibling. The roadmap
proposes a git-dep-plus-`[patch]` fallback (`../ROADMAP.md` §2.2), flagged
*verify* — cargo's patch-of-git-dep behaviour is an assumption there, not a
checked fact. Phase 1's exit criterion is both GUIs building from a fresh
recursive clone.
