# xc

A single Rust CLI in front of **zstd**, **tar**, and **7z**, with one argument
surface so you stop remembering which tool wants `-T0`, which wants `-mmt`, and
which needs `-cf` in the right order.

```
xc --zstd -19 -T0 folder file.tar.zst
```

= tar up `folder`, pipe through zstd at level 19 with all cores, write
`file.tar.zst`.

`xc` is a *new* front end, not a GNU tar drop-in. A single argument that looks
like an archive (`backup.tar.zst`, or a file whose magic we recognize) extracts
into the current directory — the way `unar` does. Anything else with one
positional is still "missing destination". Pass `-c` to force create.

## Install

```bash
cargo install --path .
```

Requires a recent stable Rust (built with 1.97).

## Usage

```bash
xc [OPTIONS] <SOURCE>... <DEST>       # create (default)
xc -x [OPTIONS] <ARCHIVE> [DEST_DIR]  # extract
xc -l [OPTIONS] <ARCHIVE>             # list
xc -t [OPTIONS] <ARCHIVE>             # test (decode, discard)
```

```bash
xc --zstd -19 -T0 folder file.tar.zst
xc folder out.tar.zst                 # zstd inferred, level 3, all cores
xc --gzip -9 project/ project.tar.gz
xc --xz src/ dest.tar.xz
xc --7z -9 project/ project.7z
xc --zstd -19 bigfile.bin bigfile.bin.zst   # single file, no tar
xc backup.tar.zst                     # one arg that looks like an archive: extract
xc -x backup.tar.zst ./restore
xc -l backup.tar.zst
xc --remove --force folder out.tar.zst  # delete sources after a successful create
xc --exclude '*.o' -C src folder ../backup.tar.zst
xc -x --strip-components 1 backup.tar.zst ./restore
xc bench --json --zstd -19 -T0 folder  # benchmark (scratch dir, no DEST)
```

A file literally named `-19` is `./-19` or anything after `--`.

### Flags

| Flag | Meaning |
|---|---|
| `--zstd` `--gzip` `--xz` `--7z` `--tar` | codec / container (else inferred from `DEST`) |
| `-<N>` / `--level N` | compression level |
| `-T<N>` / `--threads N` | workers; `-T0` = one per logical core |
| `--long[=N]` `--ultra` `--fast[=N]` | zstd long mode, levels 20–22, negative levels |
| `-f` `--force` | overwrite existing dest |
| `-v` / `-vv` | per-entry names; `-vv` adds sizes |
| `-q` | errors only (no progress bar) |
| `--exclude GLOB` `--exclude-from FILE` | skip matching paths (create and extract) |
| `-C DIR` | chdir before resolving sources and dest |
| `--dereference` | follow symlinks instead of storing them |
| `--strip-components N` | drop N leading path components on extract |
| `--buf-size BYTES` | I/O buffer size (`64k`, `1M`, etc.); overrides `XC_BUF_SIZE` |
| `--dry-run` | print the resolved plan, write nothing |
| `--remove` | delete sources after a successful create (`--force` if not a TTY) |
| `--stats[=MODE]` | wall, user, sys, cpu, peak RSS (high-water, whole process; bytes on macOS, KiB on Linux), logical input & archive bytes, ratio (3 s.f., logical), read/write MiB/s, entries split (files/dirs/links) to stderr; `--stats=phases` adds walk/read/encode/write breakdown (encode overlaps read on -T>1) |

Defaults: **level 3**, **`-T0`** (all cores). gzip is single-threaded (`-T` is
accepted and ignored; `-v` notes that). `--7z -N` is LZMA2 level, not a stream
codec.

Explicit codec flags win over the extension. A mismatch (`--gzip out.tar.zst`)
is a warning, not an error.

## Formats

| Create dest | Result |
|---|---|
| `.tar.zst` / `--zstd` + directory | tar + zstd |
| `.tar.gz` `.tgz` | tar + gzip |
| `.tar.xz` `.txz` | tar + xz |
| `.tar` / `--tar` | uncompressed tar |
| `.zst` / `.gz` / `.xz` + one file | raw compression, no tar |
| `.7z` / `--7z` | 7z / LZMA2 container |

Extract sniffs **magic bytes** first (extension is a fallback), so
`mystery.bin` that is actually `tar.zst` still extracts. Nested compression is
capped at two layers.

Archives xc writes open with system `tar`/`zstd`/`gzip`/`xz`/`7zz`; archives
those tools write open with xc.

## Safety

On extract, entries with `..`, absolute paths, or symlink targets that leave
the destination are **rejected** (Zip Slip / CWE-22). Create writes
`DEST.xc-tmp-<pid>` and renames on success; Ctrl-C removes the temp file
(exit 130).

## Caveats (v1)

- Sparse files are stored as ordinary files (holes become zeros).
- 7z does not store symlinks; pass `--dereference` to store the target, or
  they are skipped.
- Hard links are preserved in tar; 7z stores them as separate files.
- `.zip` / `.rar` / `.br` / `.lz4` and encryption are out of scope.

## Exit codes

| Code | Meaning |
|---|---|
| 0 | success |
| 1 | usage / argument error |
| 2 | completed with skipped entries |
| 3 | I/O error |
| 4 | corrupt or unsafe archive |
| 130 | interrupted |

## Performance

Measurement in Rust via `xc bench` (wall time with `Instant`, scratch dir, never overwrites user paths); orchestration optional (`scripts/bench.py` generates workloads and shells out to `xc bench`).

I/O buffer is **1 MiB** (`BufWriter` / `BufReader`). Override with
`--buf-size BYTES`, or use `XC_BUF_SIZE` as a fallback (minimum 4 KiB; the flag
wins when both are set). Sweep it with
`xc bench --buf-sizes 64k,256k,1M,4M …`. Historical sweep at `-3 -T0` on this machine
(2026-08-28 via `scripts/bench.py` wall time from `subprocess`; retained with
dated note per B21, not silently replaced — regenerated via `xc bench` on the
same workloads gives equivalent results within run-to-run noise):

| workload | `XC_BUF_SIZE` | time | archive |
|---|---|---|---|
| `large-bin` | `64 KiB` | 43.9 ms | 32.00 MiB |
| `large-bin` | `256 KiB` | 33.2 ms | 32.00 MiB |
| `large-bin` | `1 MiB` | 32.5 ms | 32.00 MiB |
| `large-bin` | `4 MiB` | 38.0 ms | 32.00 MiB |
| `many-small` | `64 KiB` | 86.7 ms | 28.2 KiB |
| `many-small` | `256 KiB` | 70.5 ms | 28.2 KiB |
| `many-small` | `1 MiB` | 65.6 ms | 28.2 KiB |
| `many-small` | `4 MiB` | 67.6 ms | 28.2 KiB |

1 MiB is the default: fastest on the many-small tree, tied for fastest on the
blob. 4 MiB does not help.

Historical matrix (2026-08-28 via `scripts/bench.py` wall time from
`subprocess`; retained with dated note per B21, regenerated via `xc bench`
on the same workloads on this machine and found equivalent within noise).
Create, zstd, Apple M1 Max (10 cores), rustc 1.97.1.
Workloads from `scripts/bench.py` (generators to be ported to Rust under B12):
**many-small** ≈ 2 000 nested ~0.5 KiB files; **large-bin** = 32 MiB
`/dev/urandom`.

| workload | flags | time | archive |
|---|---|---|---|
| `many-small` | `-3 -T1` | 67.8 ms | 27.6 KiB |
| `many-small` | `-3 -T0` | 60.9 ms | 27.6 KiB |
| `many-small` | `-19 -T1` | 229.5 ms | 21.8 KiB |
| `many-small` | `-19 -T0` | 227.2 ms | 21.8 KiB |
| `large-bin` | `-3 -T1` | 38.7 ms | 32.00 MiB |
| `large-bin` | `-3 -T0` | 30.4 ms | 32.00 MiB |
| `large-bin` | `-19 -T1` | 4.617 s | 32.00 MiB |
| `large-bin` | `-19 -T0` | 4.352 s | 32.00 MiB |

Notes:

- `-T0` beats `-T1` on the large blob at level 3 (~27% faster). At level 19
  on incompressible data, extra workers barely move the needle.
- On the many-small tree the walk is not the bottleneck at this scale;
  level 19 is ~4× level 3, threads almost don't matter.
- Random data does not shrink (archive ≈ 32 MiB). The C-like tree compresses
  to tens of KiB.

Re-run (new path: measurement in `xc bench`, `scripts/bench.py` is a thin driver
that shells out and post-processes):

```bash
python3 scripts/bench.py           # level × threads via `xc bench --json`
python3 scripts/bench.py --tune-buf
# or directly:
xc bench --json --zstd -19 -T0 folder   # wall time from Instant, scratch archive
```

`xc bench` defaults to 3 warmups plus 5 measured repetitions and reports the
median, min, max, and spread. Sweeps are a cross product and measured reps are
interleaved across configurations:

```bash
xc bench --levels 1,3,9,19 --threads 1,2,4,0 --codecs zstd,xz,gzip folder
xc bench --buf-sizes 64k,256k,1M,4M folder
xc bench --sink null --source-mode memory folder
xc bench --direction both --levels 3,9,19 folder
```

Choose `--format table` (the default), `--format json`, `--format csv`, or
`--format markdown`.
`--json` remains an alias for `--format json`. JSON output is newline-delimited:
each invocation writes a versioned `header` record, one `run` record for every
warmup and measured repetition, then a backward-compatible aggregate `summary`.
CSV writes one versioned row per run with a column header. Progress and summaries
stay on stderr, so stdout can be redirected safely:

```bash
xc bench --format json --levels 1,3,9 folder > results.ndjson
xc bench --format csv --reps 10 folder > results.csv
xc bench --format json --output results.ndjson folder
```

`--output FILE` is available with JSON and CSV and opens the file in append mode;
existing result bytes are not rewritten. Repeated CSV appends retain a single
column header. Every machine record starts with `schema_version=1` so consumers
can reject an unsupported schema explicitly.

Every JSON header, run, per-configuration result, and summary embeds the same
captured `environment`: CPU model and core counts, RAM, OS/architecture,
scratch-filesystem type, xc version and build Git SHA/profile, plus codec
implementation versions. Laptop power is recorded as `ac` or `battery` when
the operating system exposes it; otherwise `power_source` is `null`.

Sweep tables include codec, level, threads, buffer size, sink/source mode,
compression ratio, compression and decompression MiB/s, peak RSS, and
round-trip status. Use `--sort ratio`, `--sort speed` (the default), or
`--sort rss`. A star marks every Pareto-frontier row: no other row has both an
equal-or-better ratio and equal-or-better speed with at least one strict
improvement. Interactive terminals get a box-drawn table; redirects and pipes
receive plain ASCII. `--format markdown` emits the same comparison as a
copy-paste-ready Markdown table.

`--format html` writes a complete report to stdout. The report embeds its CSS
and ratio-vs-throughput SVG, groups points into one series per codec, labels
every point by level, draws the same Pareto frontier as the table, and includes
the captured environment. It contains no remote assets or network requests:

```bash
xc bench --format html --direction both --levels 1,3,9,19 folder > report.html
```

### Built-in corpora

`--corpus NAME` generates reproducible input below the benchmark scratch
directory before any timer starts. The default seed is `1592614637`
(`0x5eed5eed`); override it with `--seed N`. Every JSON/CSV run records the
profile, seed, exact logical bytes, file count, and a SHA-256 over sorted relative
paths plus file bytes.

| profile | default logical size | files | shape |
|---|---:|---:|---|
| `many-small` | 1 MiB | 2,000 | nested, small C-like source files (the Rust port of `bench.py`'s generator) |
| `few-large` | 32 MiB | 4 | large service logs, JSON-like events, and structured binary records |
| `mixed` | 32 MiB | 503 | 500 small source files plus log, structured-binary, and deterministic-noise blobs |
| `incompressible` | 32 MiB | 1 | deterministic SplitMix64 byte stream; isolates encoder throughput, not ratio |
| `highly-compressible` | 32 MiB | 1 | repeated seeded records for a compression-ratio ceiling |
| `source-tree` | 8 MiB | 2,000 | nested Rust, C, header, TOML, and Markdown files |

`few-large` and `mixed` deliberately contain realistic compressible large data,
so level sweeps answer a ratio question; `incompressible` deliberately does not.
File sizes are divided deterministically, and all pseudo-random fields use the
in-tree SplitMix64 generator, so the same xc version, profile, seed, size, and
file count produce the same corpus hash on every platform.

```bash
xc bench --corpus many-small --levels 1,3,9
xc bench --corpus few-large --corpus-size 64M --corpus-files 8 --seed 42
xc bench --corpus incompressible --sink null
xc bench /path/to/silesia                     # external corpora remain paths
```

Generated data is deleted with the scratch directory. `--keep-corpus` preserves
it and prints its path. Before writing, xc checks free space for the requested
logical bytes plus filesystem/file overhead and refuses the run when space is
insufficient.

Workload shape is measured before timing for generated and external corpora.
Machine results and the HTML report include regular-file count, logical bytes,
nearest-rank p50/p90/maximum file sizes, and byte-frequency Shannon entropy.
Entropy work is deterministic and bounded to 1 MiB spread across at most 128
lexicographically sampled files; both the actual sampled bytes/files and those
limits travel with the estimate, so its cost and precision are visible.

`--sink null` discards archive data while retaining its final byte count and a
CRC32 of the output write stream. `--source-mode warm` pre-reads files outside
the timed interval; `memory` preloads up to 512 MiB and then encodes from RAM.
`cold` means no deliberate pre-read—it does not evict the operating system page
cache (explicit cache control is tracked separately in B18).

`--direction decompress` builds one untimed artifact per configuration and
reuses it for every decompression warmup and repetition. `--direction both`
reports compression and decompression separately, extracts once outside the
timed intervals, and compares SHA-256 content hashes. A mismatch is emitted as
`INVALID` (and exits 4), so a fast but incorrect round trip cannot appear as a
valid benchmark row. Null output is compression-only because decompression
requires a reusable artifact.
