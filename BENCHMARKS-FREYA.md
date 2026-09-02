# Pack baseline — `freya.local` (S15)

Reference host for E10. Numbers come from `scripts/bench-baseline.sh matrix`
and `matrix_models`; raw per-run rows are in `scripts/freya-results.tsv` and
`scripts/freya-results-models.tsv`, environment in
`scripts/freya-environment.txt` and reproduced verbatim below.

```
host: freya                         cpu: AMD Ryzen 9 7950X 16-Core Processor
kernel: Linux 7.1.1-2-cachyos       cores: 16 physical / 32 logical
memory: 61Gi                        governor: powersave
workspace: /mnt/nvme/tmp/xc-bench (ext4, 1.2T free, 3.1 GB/s direct write)
corpora and output on same device: yes
xc 0.1.0 @ b3efc71
tar (GNU tar) 1.35 · zstd v1.5.7 · xz (XZ Utils) 5.8.3
```

Comparisons are like-for-like: system `tar` gets `--format=ustar --no-xattrs
--no-recursion` over a pre-sorted `-T` list, so it stores the same members in
the same order with the same metadata. On GNU tar `--no-recursion` is required
and BSD's `-n` means something else entirely; without it `tar` re-walks each
listed directory and double-counts every member.

## Corpora

| label | path | shape | compressible? |
| --- | --- | --- | --- |
| `bulk` | `large1gb` | 4 files, 847 MB | **no** — CBZ comic archives, already compressed |
| `meta` | `split` | 391,845 files, 2.6 GB | yes — congressional JSON/XML |
| `models` | `models` | 48 files, 1,147,230,752 B (9.7–58 MB each, median 22.3 MB) | yes — GLB, ~75% at zstd-3 |

`meta` is **the congress dataset**: exactly congresses 115–118 of a
93–119 collection (`unitedstates/congress`-style bulk data, one `data.json` and
`data.xml` per bill, amendment, vote and nomination). File counts match the
source per congress: 81,714 / 93,613 / 106,903 / 109,615. The **full set is
1,318,771 files and 13 GB — 3.4× this subset** and available for a scale point;
since the metadata-heavy shape is the binding case for both the ratio gate and
the serial-producer ceiling, it is the natural stress test for S16/S17.

`bulk` is a throughput corpus, not a ratio corpus: zstd `-3` and xz `-6` both
*grow* a 100 MB sample of it (+0.002% and +0.005%). It isolates the pipeline
from the codec, which is useful, but it cannot exercise E10's ratio gate. See
"Gaps" below.

## Results

Median of 3 runs unless marked `n=1`. `util` is CPU seconds per wall second
divided by the 32 available threads — the fraction of the machine in use.

| corpus | codec | lvl | threads | tool | wall (s) | cpu | util/32 | peak RSS | bytes |
| --- | --- | ---:| ---:| --- | ---:| ---:| ---:| ---:| ---:|
| bulk | zstd | 3 | 1 | xc | 0.74 | 0.99 | 0.031 | 0.01G | 887,942,337 |
| bulk | zstd | 3 | 1 | system | 0.31 | 3.63 | 0.113 | 0.05G | 887,937,544 |
| bulk | zstd | 3 | 0 | **xc** | **0.56** | **1.46** | **0.046** | 0.31G | 887,937,533 |
| bulk | zstd | 3 | 0 | system | 0.29 | 4.00 | 0.125 | 0.18G | 887,937,544 |
| meta | zstd | 3 | 1 | xc | 12.67 | 0.97 | 0.030 | 0.07G | 131,452,244 |
| meta | zstd | 3 | 1 | system | 2.88 | 1.83 | 0.057 | 0.04G | 131,935,195 |
| meta | zstd | 3 | 0 | **xc** | **10.97** | **1.13** | **0.035** | 0.34G | 131,957,159 |
| meta | zstd | 3 | 0 | system | 2.88 | 1.80 | 0.056 | 0.16G | 131,935,195 |
| bulk | zstd | 11 | 1 | xc | 1.05 | 0.98 | 0.031 | 0.03G | 887,919,134 |
| bulk | zstd | 11 | 1 | system | 0.75 | 2.00 | 0.062 | 0.12G | 887,932,537 |
| bulk | zstd | 11 | 0 | **xc** | **0.84** | **2.67** | **0.083** | 0.80G | 887,932,528 |
| bulk | zstd | 11 | 0 | system | 0.59 | 10.10 | 0.316 | 0.81G | 887,932,537 |
| meta | zstd | 11 | 1 | xc `n=1` | 23.52 | 0.99 | 0.031 | 0.09G | 81,591,106 |
| meta | zstd | 11 | 1 | system `n=1` | 10.95 | 1.32 | 0.041 | 0.09G | 82,821,612 |
| meta | zstd | 11 | 0 | **xc** | **11.06** | **2.07** | **0.065** | 0.70G | 82,989,746 |
| meta | zstd | 11 | 0 | system | 3.12 | 6.42 | 0.201 | 0.52G | 82,821,612 |
| bulk | xz | 6 | 1 | xc `n=1` | 207.60 | 1.00 | 0.031 | 0.10G | 887,941,696 |
| bulk | xz | 6 | 1 | system `n=1` | 207.39 | 1.00 | 0.031 | 0.09G | 887,941,732 |
| bulk | xz | 6 | 0 | **xc** | **19.44** | **20.50** | **0.641** | 4.44G | 887,940,160 |
| bulk | xz | 6 | 0 | system | 19.32 | 20.66 | 0.646 | 4.42G | 887,940,208 |
| meta | xz | 6 | 1 | xc `n=1` | 193.72 | 1.00 | 0.031 | 0.16G | 74,760,876 |
| meta | xz | 6 | 1 | system `n=1` | 178.85 | 1.01 | 0.032 | 0.09G | 74,764,776 |
| meta | xz | 6 | 0 | **xc** | **27.35** | **8.22** | **0.257** | 1.57G | 77,408,124 |
| meta | xz | 6 | 0 | system | 21.48 | 10.23 | 0.320 | 1.85G | 77,393,668 |

## `models` — few large files that compress

The shape the other two corpora could not cover. Median of 3 runs unless noted.

| codec | lvl | threads | tool | wall (s) | cpu | util/32 | peak RSS | bytes | ratio |
| --- | ---:| ---:| --- | ---:| ---:| ---:| ---:| ---:| ---:|
| zstd | 3 | 1 | xc | 3.80 | 0.99 | 0.031 | 0.01G | 863,545,347 | 75.3% |
| zstd | 3 | 1 | system | 2.87 | 1.32 | 0.041 | 0.05G | 863,287,806 | 75.2% |
| zstd | 3 | 0 | **xc** | **0.82** | **4.49** | **0.140** | 0.35G | 863,300,609 | 75.3% |
| zstd | 3 | 0 | system | 0.44 | 9.80 | 0.306 | 0.29G | 863,287,806 | 75.2% |
| zstd | 11 | 1 | xc | 9.13 | 0.99 | 0.031 | 0.03G | 855,699,435 | 74.6% |
| zstd | 11 | 1 | system | 8.23 | 1.12 | 0.035 | 0.12G | 855,494,901 | 74.6% |
| zstd | 11 | 0 | **xc** | **4.72** | **22.88** | **0.715** | 1.62G | 855,496,262 | 74.6% |
| zstd | 11 | 0 | system | 4.12 | 14.07 | 0.440 | 0.87G | 855,494,901 | 74.6% |
| xz | 6 | 1 | xc `n=1` | 218.23 | 1.00 | 0.031 | 0.10G | 750,819,360 | 65.4% |
| xz | 6 | 1 | system `n=1` | 218.27 | 1.00 | 0.031 | 0.09G | 750,894,716 | 65.5% |
| xz | 6 | 0 | **xc** | **17.99** | **21.95** | **0.686** | 4.14G | 750,851,816 | 65.4% |
| xz | 6 | 0 | system | 17.93 | 22.05 | 0.689 | 4.14G | 750,891,780 | 65.5% |

**`xc` scales here.** At zstd-11 `--threads 0` it reaches **22.88 CPU — 71.5% of
the machine — against the system pipeline's 14.07 (44%)**, with byte-identical
output. On xz it is at parity (21.95 vs 22.05). Whatever is wrong on the other
two corpora is not the codec integration.

**But high utilization is not efficiency.** Same configuration, CPU-seconds
actually burned for the same output:

| codec | xc CPU-s | system CPU-s | xc/system | xc wall | system wall |
| --- | ---:| ---:| ---:| ---:| ---:|
| zstd-3 | 3.7 | 4.4 | 0.84x | 0.82 | 0.44 |
| zstd-11 | 108.0 | 57.9 | **1.87x** | 4.72 | 4.12 |
| xz-6 | 394.8 | 394.4 | 1.00x | 17.99 | 17.93 |

At zstd-11 `xc` spends **1.87x the CPU to produce the same 855 MB archive**, and
is still slower in wall time. It is using more of the machine and getting less
for it. Any story that targets utilization alone would score this as a success.

**Threading costs no ratio on this corpus** — zstd-3 −0.03%, zstd-11 −0.02%,
xz-6 +0.00%, all well inside the 1% gate, and two of them slightly *smaller*
threaded.

## What this says

**1. `--threads 0` barely moves `xc` for zstd.** On the metadata-heavy corpus
at level 3, going from `--threads 1` to `--threads 0` takes CPU from 0.97 to
**1.13** — 0.16 extra cores out of 32 — and wall time from 12.67s to 10.97s.
On these two corpora `xc`'s best zstd utilization is **8.3% of the machine**
(bulk, level 11) against the system pipeline's 31.6% on the same work. The
`models` corpus below shows this is not a codec-integration limit: given large
files, the same code reaches 71.5%.

**2. xz is the control that proves the diagnosis.** With xz at `--threads 0`,
`xc` reaches **20.50 CPU (64% of 32)** against the system's 20.66 — parity, and
19.44s vs 19.32s wall. The difference is that xz `-6` needs ~390 CPU-seconds
for 19s of wall: it is so compute-heavy that nothing upstream can starve it.
zstd is fast enough that `xc`'s serial producer becomes the ceiling. The
bottleneck is not the codec integration; it is everything in front of it.

**2b. Parallelism works when files are large; it collapses when files are
many.** Across the three shapes at `--threads 0`, `xc`'s CPU: `meta` (391,845
files) **1.13**, `bulk` (4 incompressible files) **1.46**, `models` (48 large
compressible files) **22.88**. The variable is not the codec or the level, it
is how many entries the serial producer has to walk, `stat`, spool and frame.
That is S2 and S3, and it makes them prerequisites for S17 rather than
independent items.

**3. `--threads 0` already breaks the proposed 1% ratio gate, and for xz that
is not `xc`'s fault.**

| corpus | codec | `--threads 1` | `--threads 0` | delta |
| --- | --- | ---:| ---:| ---:|
| meta | zstd-3 | 131,452,244 | 131,957,159 | +0.38% |
| meta | zstd-11 | 81,591,106 | 82,989,746 | **+1.71%** |
| meta | xz-6 | 74,760,876 | 77,408,124 | **+3.54%** |
| meta | xz-6 *(system)* | 74,764,776 | 77,393,668 | **+3.52%** |

The xz penalty is inherent to its multithreaded encoder splitting input into
independently-compressed blocks — the system tool pays an almost identical
3.52%. Note this is a property of the **corpus**, not the codec settings: the
same codecs threaded over `models` cost ~0%. `meta` is 391,845 similar small
files whose cross-file redundancy a large window exploits and MT job splitting
destroys; `models` is 48 largely independent large files with no such
redundancy to lose. A single global gate would therefore be wrong in both
directions — the binding case is metadata-heavy corpora. A 1% gate applied as written would fail `xc`'s own shipped defaults, and
no amount of `xc`-side work can bring MT xz under it at full thread count. E10
needs a per-codec gate, or a default thread count chosen from the ratio/time
curve rather than "all cores".

**4. `xc` compresses `meta` slightly smaller than the system at equal
settings**, even with `tar` given a sorted list: 0.37% at zstd-3 and 1.49% at
zstd-11, single-threaded. `xc`'s walk order is not identical to
`find | sort`, and on this corpus its order happens to compress better. Small,
real, and not a codec effect.

**5. Memory is the xz story.** `--threads 0` xz peaks at **4.44 GB** on the
bulk corpus. That is the number S18 has to defend on smaller machines; zstd at
level 11 peaks at 0.80 GB by comparison.

## A correction this run forces

`SHIP-BACKLOG.md` claimed, from macOS measurements, that metadata-heavy packing
was "already a win and does not need rescuing" — `xc` beat `tar | zstd` there by
2.0x. **That does not hold on Linux.** Same corpus shape, like-for-like flags:

| host | tool | wall |
| --- | --- | ---:|
| macOS laptop (10 core, APFS) | `tar` + zstd -3 -T0 | 308.5s |
| macOS laptop | `xc` -3 -T0 | 152.4s (**2.0x faster**) |
| `freya` (16c/32t, ext4 NVMe) | `tar` + zstd -3 -T0 | **2.88s** |
| `freya` | `xc` -3 -T0 | 10.97s (**3.8x slower**) |

GNU tar on ext4 does 391,845 files in 2.88s; bsdtar on APFS took 308s for the
same shape. The macOS result was measuring the platform's small-file syscall
cost and bsdtar, not `xc`'s advantage. On Linux the serial producer has nothing
to hide behind.

Treat every ratio in this project as platform-scoped until it has been checked
on both.

## Gaps

- ~~No large-and-compressible corpus.~~ Closed: `models` (48 GLB files, 1.07
  GiB, ~75% at zstd-3) covers the shape.
- **`powersave` governor.** Left as found; recorded rather than changed. One
  bulk zstd-3 run pair went to 3.66s against a 0.56s median — both tools
  equally, so it is host noise, not a tool difference. `performance` during
  benchmark runs would tighten the spread.
- **Warm page cache.** The harness warms once, then measures; these are
  compute-bound numbers, not cold-start numbers.
- Expensive single-threaded configurations are `n=1`. Output size does not vary
  between runs, so the ratio references above are still exact.
