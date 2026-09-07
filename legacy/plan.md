# xc — plan

A single Rust CLI that fronts **zstd**, **tar**, and **7z** with one consistent
argument surface, so you stop remembering which tool wants `-T0`, which wants
`-mmt`, and which needs `-cf` in the right order.

Reference invocation (the shape everything else is designed around):

```
xc --zstd -19 -T0 folder file.tar.zst
```

= "tar up `folder`, pipe through zstd at level 19 with all cores, write `file.tar.zst`".

---

## 1. Scope

**In scope (v1)**

- Create archives: `tar`, `tar.zst`, `tar.gz`, `tar.xz`, plain `.zst` (single file), `.7z`
- Extract any of the above, with format auto-detected from magic bytes (extension as fallback)
- List contents without extracting
- Level, thread-count, and codec selection with a uniform flag vocabulary
- Sane defaults: `-T0` (all cores) and level 3 for zstd unless told otherwise

**Out of scope (v1)** — recorded so they don't creep in

- `.zip`, `.rar`, `.br`, `.lz4` (the dispatch table is built to accept them later)
- Encryption (7z AES is a v2 item; see §11)
- Incremental / append-to-existing-archive
- Network sources, remote destinations
- A daemon or server mode

**Non-goal:** bit-for-bit CLI compatibility with GNU tar. `xc` is a *new* front
end, not a drop-in replacement. It should be predictable, not familiar.

---

## 2. CLI specification

```
xc [OPTIONS] <SOURCE>... <DEST>          # create  (default mode)
xc -x [OPTIONS] <ARCHIVE> [DEST_DIR]     # extract
xc -l [OPTIONS] <ARCHIVE>                # list
```

### Mode

| Flag | Long | Meaning |
|---|---|---|
| `-c` | `--create` | Create an archive (default when neither `-x` nor `-l` given) |
| `-x` | `--extract` | Extract |
| `-l` | `--list` | List entries, no writes |
| `-t` | `--test` | Decode fully, verify, discard output |

### Codec selection

| Flag | Meaning |
|---|---|
| `--zstd` | zstd codec |
| `--gzip` | gzip codec |
| `--xz` | xz/LZMA2 codec |
| `--7z` | 7z container (not a stream codec — see §5) |
| `--tar` | tar with no compression |
| *(none)* | infer from `DEST` extension |

Explicit codec flags **win** over the extension. Mismatch (`--gzip out.tar.zst`)
is a warning, not an error — the flag is honored and the filename is reported as
misleading.

### Tuning

| Flag | Meaning |
|---|---|
| `-<N>` | Compression level, e.g. `-19`, `-9`, `-1`. Range clamped per codec. |
| `--level <N>` | Same, explicit form |
| `-T<N>` / `-T <N>` | Worker threads. `-T0` = one per logical core. |
| `--long[=<N>]` | zstd long-distance matching (default window log 27 when bare) |
| `--ultra` | Unlock zstd levels 20–22 (required, mirrors upstream zstd) |
| `--fast[=<N>]` | zstd negative levels |

### Behavior

| Flag | Meaning |
|---|---|
| `-f`, `--force` | Overwrite existing destination |
| `-k`, `--keep` | Keep sources (default; present for muscle memory) |
| `-v`, `--verbose` | Per-entry logging; `-vv` adds per-entry sizes |
| `-q`, `--quiet` | Errors only, no progress bar |
| `--exclude <GLOB>` | Repeatable |
| `--exclude-from <FILE>` | One glob per line |
| `-C`, `--directory <DIR>` | chdir before resolving sources |
| `--dereference` | Follow symlinks instead of storing them |
| `--strip-components <N>` | Extract-side path stripping |
| `--dry-run` | Print the plan (codec, level, threads, entry count), write nothing |

### Worked examples

```bash
xc --zstd -19 -T0 folder file.tar.zst   # the reference case
xc folder out.tar.zst                   # same codec, default level 3, all cores
xc -19 --long src/ dist/ backup.tar.zst # multiple sources into one archive
xc --7z -9 project/ project.7z
xc -x backup.tar.zst ./restore
xc -l backup.tar.zst
xc --zstd -19 bigfile.bin bigfile.bin.zst  # single file, no tar layer
```

---

## 3. Argument parsing (the part that is actually hard)

`-19` and `-T0` are not clap-shaped. Two specific problems:

1. **`-19`** looks like a cluster of short flags `-1 -9`, or like a negative
   number. clap will reject or mis-split it.
2. **`-T0`** is a short flag with an attached value where `0` is meaningful and
   must not be confused with "no value".

**Decision: a normalizing pre-pass over `std::env::args_os()` before clap sees
anything.** This is what zstd and xz effectively do, and it keeps clap's derive
API usable for everything else.

The pre-pass walks argv left to right and rewrites:

- `-<digits>` → `--level <digits>` (only when the whole token after `-` is digits)
- `-T<digits>` → `--threads <digits>`
- `-T` followed by a digit token → `--threads <that token>`
- everything after a literal `--` → passed through untouched
- short clusters containing a digit (`-cf9`) → rejected with a clear message
  rather than guessed at

Rules that keep this from being a footgun:

- The rewrite is a pure function `normalize(Vec<OsString>) -> Result<Vec<OsString>>`
  with no I/O, so it is directly unit-testable — this is the single highest-value
  test target in the project (§12).
- A file literally named `-19` is reachable via `--` or `./-19`. Documented.
- `--dry-run` echoes the *normalized* argv so users can see what xc thought they meant.

**Positional disambiguation:** in create mode the **last** positional is `DEST`,
all earlier ones are sources. Guard rails, because getting this wrong destroys
data:

- Refuse if `DEST` exists and is a directory
- Refuse if `DEST` exists and `--force` was not given
- Refuse if `DEST` is also listed as a source
- Refuse if `DEST` lives *inside* one of the source directories (self-inclusion
  loop) unless `--force`
- Only one positional in create mode → error suggesting the likely intent

---

## 4. Module layout

```
src/
  main.rs          thin: normalize argv -> parse -> dispatch -> map errors to exit codes
  cli.rs           clap derive structs, post-parse validation
  argv.rs          the normalizing pre-pass (§3), pure, heavily tested
  plan.rs          Cli -> Job: resolved codec, level, threads, sources, dest, mode
  format.rs        magic-byte sniffing + extension mapping + dispatch table
  source.rs        walk sources, apply excludes, resolve symlinks, deterministic order
  archive/
    mod.rs         trait Archiver / trait Extractor
    tar.rs         tar streaming writer + reader
    sevenzip.rs    7z container path
  codec/
    mod.rs         trait Encoder: Write, trait Decoder: Read
    zstd.rs        level, workers, long mode, checksum
    gzip.rs
    xz.rs
  progress.rs      indicatif wiring; no-ops when !tty or --quiet
  error.rs         thiserror types + exit-code mapping
```

The core abstraction is deliberately small:

```rust
trait Codec {
    fn encoder(&self, w: Box<dyn Write + Send>, opts: &Tuning)
        -> Result<Box<dyn Write + Send>>;
    fn decoder(&self, r: Box<dyn Read + Send>)
        -> Result<Box<dyn Read + Send>>;
}
```

Adding lz4 or brotli later = one file in `codec/` + one row in the dispatch table.

---

## 5. The 7z asymmetry (read this before writing code)

tar+zstd is a **stream pipeline**: `walk -> tar -> encode -> file`. It never
needs to seek, and memory is O(buffer).

7z is **not**. It is a container that owns its own compression, its header sits
at the end, and the writer needs a seekable sink and often a full entry list up
front. It cannot be expressed as `Box<dyn Write>` in the middle of the same pipe.

So `Archiver` has two implementations with genuinely different shapes, and the
codec traits **do not apply** to the 7z path — `--7z -9` maps onto 7z's own
LZMA2 level, not onto anything in `codec/`. Trying to force one abstraction over
both is the most likely way this codebase gets ugly. Keep them separate and let
`plan.rs` be the thing that knows which world a job lives in.

Combinations like `--7z --zstd` are rejected at parse time.

---

## 6. Data flow

**Create (tar.zst):**

```
sources -> source::walk (excludes, sorted, stable)
        -> tar::Builder<CountingWriter<ZstdEncoder<BufWriter<File>>>>
        -> finish() -> flush encoder -> fsync -> rename temp into place
```

Write to `DEST.xc-tmp-<pid>` and rename on success, so an interrupted run never
leaves a half-written archive at the real path. Remove the temp on error.

**Create (single file, `.zst` with no `.tar`):** skip the tar layer entirely,
stream the file through the encoder. Detected by: exactly one source, source is
a regular file, dest extension has no `.tar` component.

**Extract:**

```
open -> sniff magic (§7) -> decoder -> tar::Archive -> unpack entries
```

with path sanitization on **every** entry (§11).

---

## 7. Format detection

Magic bytes first, extension only as a tiebreak — an archive named `.bin` should
still extract.

| Format | Magic |
|---|---|
| zstd | `28 B5 2F FD` |
| gzip | `1F 8B` |
| xz | `FD 37 7A 58 5A 00` |
| 7z | `37 7A BC AF 27 1C` |
| tar | `ustar` at offset 257 |

Detection reads a small prefix, then the reader is reconstructed with the prefix
pushed back (`Chain<Cursor<[u8]>, File>`) so nothing is consumed. After
decompressing one layer, sniff again — that is how `.tar.zst` is discovered
without trusting the filename.

Cap the layer count (2) so a nested-bomb file can't drive unbounded recursion.

---

## 8. Threading

- `-T0` → `std::thread::available_parallelism()`, floor of 1.
- **zstd:** set `nbWorkers` on the encoder. This requires libzstd built with
  multithreading. **Verify at build time** whether the `zstd` crate's default
  features give us `zstdmt`; if not, enable it explicitly and add a runtime
  check that warns (not fails) when `-T>1` was requested but the library is
  single-threaded — silently ignoring `-T0` at level 19 is a bad surprise.
- **xz:** liblzma multithreaded encode; multithreaded *decode* only for streams
  written with blocks.
- **gzip:** single-threaded. `-T` is accepted and ignored with a note under `-v`.
- **7z:** thread count handed to the 7z layer.
- The tar walk stays single-threaded and feeds the encoder. The encoder's worker
  pool is where parallelism lives; a parallel walker would reorder entries and
  break reproducibility for little gain. Revisit only if profiling shows the
  walk is the bottleneck (it will be for many-small-files, so: measure).

---

## 9. Dependencies

| Crate | For | Note |
|---|---|---|
| `clap` (derive) | args | after the argv pre-pass |
| `tar` | tar read/write | pure Rust, streaming |
| `zstd` | zstd | libzstd bindings; confirm multithread feature |
| `flate2` | gzip | |
| `xz2` or `liblzma` | xz | pick one at M3; `liblzma` is the more actively maintained fork |
| `sevenz-rust2` | 7z | **verify** current version supports *writing* with the compressors we need; if not, fall back to shelling out to a system `7z`/`7zz` binary behind the same `Archiver` impl |
| `walkdir` | source traversal | |
| `globset` | `--exclude` | |
| `indicatif` | progress | |
| `anyhow` + `thiserror` | errors | `thiserror` in lib, `anyhow` at the top |
| `assert_cmd`, `predicates`, `tempfile` | tests | dev only |

Version numbers are deliberately not pinned here — resolve them with `cargo add`
at M0 and record what actually landed. The two entries marked **verify** are the
real risk; check them before M4 rather than discovering it late.

---

## 10. Output, errors, exit codes

- Progress bar only when stderr is a TTY and not `--quiet`. Everything
  informational goes to **stderr** so `xc -l` output stays pipeable.
- Errors name the *entry*, not just the syscall: `xc: folder/a/b.txt: permission denied`.
- Unreadable file mid-archive → warn, skip, continue, and exit 2 at the end
  (partial success is visible, not silent).

| Code | Meaning |
|---|---|
| 0 | success |
| 1 | usage / argument error |
| 2 | completed with skipped entries |
| 3 | I/O error |
| 4 | corrupt or unrecognized archive |
| 130 | interrupted (temp file cleaned up) |

---

## 11. Correctness and safety

- **Path traversal on extract (Zip Slip).** Reject entries containing `..`,
  absolute paths, or (on Windows) drive prefixes. Canonicalize the destination
  and confirm every resolved output path is still inside it — including after
  symlink resolution, since a symlink entry extracted first can redirect later
  writes outside the tree. This is a hard requirement, not a nice-to-have; it
  gets a dedicated test with a hand-built malicious tar.
- **Symlinks:** stored as links by default; `--dereference` follows them.
  Detect walk cycles and refuse rather than looping forever.
- **Hard links:** preserved by tar; note that 7z handling differs.
- **Permissions and mtime:** preserved on Unix. `--no-same-permissions` deferred.
- **Long paths and non-UTF-8 names:** use `OsStr`/`Path` end to end; never
  `to_string_lossy()` on a path that will be written back.
- **Sparse files:** not specially handled in v1. Document it.
- **Determinism:** sorted walk order, so the same input tree yields a
  byte-identical archive. Makes tests meaningful and diffs useful.
- **Ctrl-C:** signal handler removes the temp file before exiting 130.

---

## 12. Testing

Ranked by value:

1. **`argv::normalize` unit tests.** Every form of `-19`, `-T0`, `-T 4`, `-T0 -19`,
   `--`, `-19` as a filename, malformed clusters. Pure function, fast, and it is
   where the weird bugs will be.
2. **Round-trip property tests.** Generate a tree (nested dirs, empty dirs,
   symlinks, unicode names, a 0-byte file, a >4 GiB file behind `--ignored`),
   create, extract to a new location, assert trees are identical including modes.
   Run across every codec.
3. **Zip Slip test** with a crafted tar containing `../../evil` and an
   absolute-path entry. Must fail closed.
4. **Interop.** Archives xc writes must open with system `tar`/`zstd`/`7z`;
   archives those tools write must open with xc. Gate on the binaries existing so
   CI stays green without them.
5. **CLI surface** via `assert_cmd`: exit codes, refusal to clobber, mismatch warning.
6. **Bench** (criterion or a script) on a realistic tree: linux-source-shaped
   many-small-files vs. one large binary. Track level 3 vs 19, `-T1` vs `-T0`.

---

## 13. Milestones

| # | Deliverable | Done when |
|---|---|---|
| M0 | Skeleton: cargo init, deps resolved, `argv.rs` + its tests, `--dry-run` prints the parsed plan | `xc --zstd -19 -T0 folder file.tar.zst --dry-run` prints the right plan |
| M1 | Create tar.zst end to end, temp+rename, level/threads wired | The reference command produces a file system `zstd -d \| tar t` can read |
| M2 | Extract + list + magic sniffing + path sanitization | Round-trip and Zip Slip tests pass |
| M3 | gzip, xz, plain `.zst`, extension inference | Dispatch table covers the v1 matrix |
| M4 | 7z create/extract | 7z interop test passes against the system binary |
| M5 | Progress, `--exclude`, `-C`, `--strip-components`, verbose levels | CLI surface tests pass |
| M6 | Benchmarks, buffer-size tuning, README | Numbers recorded for the two workload shapes |
| M7 | v1 follow-ups: unar-style `xc ARCHIVE`, `--remove` | One-arg extract when it looks like an archive; `--remove` needs `--force` off-TTY |

M0–M2 is the useful core; the reference command works at M1.

---

## 14. Open questions

1. **Does `sevenz-rust2` write what we need today?** **Yes (M4).** Native LZMA2
   write/read; interop against `7zz`. No shell-out.
2. **`xz2` vs `liblzma`** — **`liblzma` 0.4.8** with `parallel` (M3).
3. **Static vs system libzstd.** **Vendored** via `zstd-sys` (default), `zstdmt`
   enabled explicitly.
4. **Should `xc` delete sources after archiving with an explicit `--remove`?**
   **Yes (M7).** `--remove` after a fully successful create. Off a TTY it
   requires `--force`. On a TTY, confirm `[y/N]`. Refuses `.` / `..` and dest
   inside a source. Conflicts with `-k` / `--keep`.
5. **`xc` with no mode flag and one argument** — **extract if it looks like an
   archive (M7).** Extension or magic; otherwise still "missing destination".
   Explicit `-c` never auto-extracts. Extract-to-cwd is not treated as
   overwriting sources.
