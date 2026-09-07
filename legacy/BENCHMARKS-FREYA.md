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

---

# S16 — where the cores actually go

Measured after S2 and S3, so this describes the producer as it now is, not the
syscall-bound one E10 was written against. No instrumentation was needed: a
`--format tar` run is the producer with the codec removed, and the difference
to `tar.zst` at the same thread count is the codec.

All figures CPU-seconds, median of 3, `freya.local`.

| corpus | producer alone | +codec L3 | codec L3 | +codec L11 | codec L11 |
| --- | ---:| ---:| ---:| ---:| ---:|
| `split` (391,845 files) | **5.74** | 6.99 | 1.25 | 18.02 | 12.28 |
| `models` (48 files) | 0.39 | 3.32 | 2.93 | 8.52 | 8.13 |
| `large1gb` (4 files) | 0.31 | 0.61 | 0.30 | 0.81 | 0.50 |

*Caveat: the producer figure is an upper bound. `--format tar` writes the whole
uncompressed stream (2.6 GB for `split`), so its CPU includes write work the
compressed pipeline does not do. It does not change any conclusion below —
at L3 the codec is 1.25s against a producer of at most 5.74s.*

## Amdahl headroom

With the producer serial and the codec parallel across 32 threads, the best
achievable wall time is `producer + codec/32`:

| corpus | level | predicted floor | measured `-T0` | verdict |
| --- | ---:| ---:| ---:| --- |
| `split` | 3 | 5.78s | **5.48s** | at the floor |
| `split` | 11 | 6.12s | **5.62s** | at the floor |
| `models` | 3 | 0.48s | **0.44s** | at the floor |

Measured slightly *below* the predicted floor in each case, because the
producer overlaps with codec work rather than running strictly before it. The
conclusion is the same either way.

**`split` is producer-bound at every level tested.** At level 3 the codec is
18% of the CPU, so the maximum speedup available from *any* codec threading is
**1.22×** — and it is already achieved. At level 11 the codec is 68% of the
CPU, yet the wall floor is still the producer's 5.74s.

## Is the codec ever the bottleneck?

- **`split`: no, at any level.** The producer dominates the wall clock. Codec
  tuning cannot move it.
- **`models`: yes at level 3**, and `--threads 0` already reaches the Amdahl
  floor (7.6× speedup over `--threads 1`). Nothing left to win.
- **`large1gb`: no.** Incompressible and I/O-bound; producer and codec are both
  ~0.3 CPU-seconds.

## The finding that changes S17

At level 11 on `models`, threading is not a cheap speedup. Interleaved, n=5:

| | wall | CPU-seconds |
| --- | ---:| ---:|
| `--threads 1` | 9.15s | 8.5 |
| `--threads 0` | 6.79s | **95.1** |

**~11× the CPU for a 1.3× wall gain.** This is mostly zstd, not `xc`: the
system pipeline shows the same shape at this level (S15 measured `tar | zstd
-11 -T0` at ~58 CPU-seconds against ~9 single-threaded, 6.3× for 2×). On a
shared machine, a laptop on battery, or anything metered, that is a bad trade
being made silently by a default.

`models` at level 11 is also the noisiest configuration measured anywhere here:
the same binary gave 4.75s and 6.79s in different sessions, ~30% apart. Treat
single measurements of it with suspicion.

## What this means for E10

S17 was written to raise CPU utilization toward 60% of the machine. That target
is now wrong twice over:

1. **On the metadata-heavy shape there is no headroom to claim.** The codec is
   18% of the work at level 3 and the run is already at the Amdahl floor. The
   only way to make `split` faster is to make the *producer* faster or
   parallel — which is S7, not S17.
2. **On the bulk shapes the floor is already reached**, and pushing further up
   the thread count buys wall time at roughly 10× the CPU.

The open question S17 should actually answer is therefore not "how do we use
more cores" but "**what thread count is worth it**" — which is S20's curve, and
a per-codec default chosen off it.

The producer itself is now **5.74 CPU-seconds for 391,845 files — 14.6 µs per
file**, after S2 and S3 removed 6 of 9 per-entry syscalls. Making that parallel
is the only remaining lever on the shape that matters most.


---

# S18 — xz threads, block size, and memory

## First: multithreaded xz was almost unreachable

`--threads N` with `--format tar.xz` was refused on the `pack` surface —
"format 'tar.xz' supports one encoder thread" — while `--threads 0` slipped
past the same `> 1` test, resolved to every core, and produced a genuinely
multithreaded archive. Verified by block count: `-T1` gives one block, `-T0`
gives five on the same input. The feature worked; only the one value the error
implied was unavailable could reach it. Every xz number in S15 above was
therefore measuring MT xz correctly, but no user could have asked for it by
name.

## Thread curve — `models`, 1.1 GiB, few large files

Preset 6 (`balanced`):

| threads | wall | CPU | peak RSS | bytes | vs `-T1` |
| ---:| ---:| ---:| ---:| ---:| ---:|
| 1 | 230.00s | 229.07s | 99 MiB | 750,819,360 | — |
| 2 | 117.05s | 231.64s | 316 MiB | 750,851,816 | +0.004% |
| 4 | 64.64s | 254.07s | 625 MiB | 750,851,816 | +0.004% |
| 8 | 36.76s | 280.17s | 1,196 MiB | 750,851,816 | +0.004% |
| 16 | 22.85s | 328.25s | 2,258 MiB | 750,851,816 | +0.004% |
| 32 | **18.84s** | 404.72s | 4,201 MiB | 750,851,816 | +0.004% |

Every multithreaded row is byte-identical, which is the block-size point made
below arriving early: the encoder cuts a new block every `block_size` bytes
regardless of how many workers consume them, so the archive depends on the
block size and not on the thread count.

**12.2× wall for 1.77× CPU, at +0.004% size.** That is a far better trade than
zstd level 11, where S16 measured ~11× the CPU for a 1.3× wall gain. On this
shape, more xz threads are close to free.

Preset 9 (`small`):

| threads | wall | CPU | peak RSS | vs `-T1` |
| ---:| ---:| ---:| ---:| ---:|
| 1 | 363.64s | 361.17s | 679 MiB | — |
| 2 | 181.93s | 345.61s | 2,097 MiB | +0.010% |
| 4 | 129.37s | 383.15s | 3,706 MiB | +0.010% |
| 8 | **76.50s** | 416.80s | 4,871 MiB | +0.010% |
| 16 | 76.52s | 418.65s | 4,734 MiB | +0.010% |

**It saturates at 8 threads and 16 changes nothing** — same wall to within
0.02s, same memory, same bytes. Preset 9 uses a 64 MiB dictionary and therefore
192 MiB blocks, so a 1.1 GiB input only splits about six ways. Threads past the
block count have nothing to consume.

That is the general rule, and it is the one thing to remember about xz
threading: **parallelism is capped at `input_size / block_size`, not at the
thread count.**

## Block size is the whole trade

`xz` parallelizes by cutting the stream into independent blocks. Each block
restarts the dictionary, so any match that would have crossed a boundary is
paid for again. More blocks, more parallelism, bigger archive.

How much bigger depends entirely on how much long-range redundancy the input
has — and the two corpora here disagree completely.

`split` (2.1 GiB, congress-derived, files that repeat each other across
gigabytes), preset 6 at 32 threads:

| block size | wall | CPU | peak RSS | blocks | bytes | vs `-T1` |
| ---:| ---:| ---:| ---:| ---:| ---:| ---:|
| single-threaded | ~194s | — | ~100 MiB | 1 | 74,760,876 | — |
| 24 MiB *(default)* | **21.31s** | 286.84s | 3,375 MiB | 104 | 77,408,124 | **+3.541%** |
| 48 MiB | 26.08s | 271.08s | 2,066 MiB | 52 | 76,114,232 | +1.810% |
| 96 MiB | 32.58s | 264.50s | 2,371 MiB | 26 | 75,381,960 | **+0.831%** |
| 192 MiB | 40.78s | 257.45s | 2,829 MiB | 13 | 75,043,532 | +0.378% |
| 384 MiB | 54.97s | 247.02s | 2,863 MiB | 7 | 74,910,216 | +0.200% |
| 768 MiB | 81.90s | 228.48s | 2,677 MiB | 4 | 74,842,216 | +0.109% |

The penalty halves cleanly with every doubling of block size. **The 1% ratio
gate is crossed between 48 and 96 MiB**, at which point the speedup is 5.9×
rather than 9.1×.

`models` (1.1 GiB of model weights, almost no long-range redundancy), same
settings:

| block size | wall | CPU | peak RSS | blocks | vs `-T1` |
| ---:| ---:| ---:| ---:| ---:| ---:|
| 24 MiB *(default)* | **17.49s** | 388.64s | 4,450 MiB | 46 | +0.004% |
| 96 MiB | 28.75s | 314.79s | 2,855 MiB | 12 | +0.004% |
| 192 MiB | 50.80s | 283.38s | 2,299 MiB | 6 | +0.005% |

**On this corpus bigger blocks only cost.** 96 MiB is 64% more wall time and
192 MiB is 2.9× more, and the ratio does not improve at all — it is flat to
three decimal places, and the 192 MiB row is fractionally *worse*. There was no
cross-block redundancy to lose in the first place, so every byte of block size
buys nothing and every lost block costs a worker.

## Why the default block size stays at `3 * dict_size`

That pair of tables is the argument. A block size large enough to hold the
gate on `split` makes `models` 64% slower for no gain; the one that is right
for `models` costs `split` 3.5% of its archive. No constant is correct for
both, because the quantity that decides it — how far apart matching bytes sit —
is a property of the input, not of the machine.

So `xc` keeps liblzma's default, which is also exactly what the `xz` CLI uses,
and spends its effort on making the trade visible instead:

- `--explain` names the block size and says plainly that more threads means a
  larger archive
- `XC_XZ_BLOCK_SIZE` moves it, documented in the README with this curve
- keeping the default identical to `xz` means `xc pack --format tar.xz -TN`
  and `tar | xz -TN` stay comparable, which the rest of this document depends
  on

96 MiB was considered as a default and rejected on the `models` row.

## Memory

Peak RSS is roughly **5.5 × block size per worker** — measured, not the "about
3 ×" liblzma documents, which covers its own buffers and not the queues around
them. At preset 6 and 32 threads the model predicts 4.12 GiB against a measured
4.10 GiB.

**The documented worst case is preset 9 at 32 threads: about 33 GiB.** That is
only reached with an input of at least `32 × 192 MiB ≈ 6 GiB`; below that the
block cap keeps the real figure far lower, which is why 1.1 GiB of `models`
peaked at 4.8 GiB rather than 33. `--explain` reports the bound as "up to", and
says it drops when the input is smaller.

This is the setting most likely to exhaust a smaller machine than this one:
`freya` has 61 GiB and the worst case still fits, but a 16 GiB laptop running
`--format tar.xz --level 9 --threads 0` on a large tree would not.

## Against `tar | xz`, like-for-like

System `tar` gets `--format=ustar --no-xattrs --no-recursion` and a pre-sorted
`-T` list, so both tools store the same members in the same order with the same
metadata. Without that the comparison measures pax headers and readdir order
instead of the codec.

`models`, preset 6:

| threads | tool | wall | CPU | peak RSS | bytes |
| ---:| --- | ---:| ---:| ---:| ---:|
| 1 | `xc` | 219.67s | 218.89s | 99 MiB | 750,819,360 |
| 1 | `tar \| xz` | 219.05s | 218.90s | 94 MiB | 750,894,716 |
| 8 | `xc` | 35.98s | 273.14s | 1,199 MiB | 750,851,816 |
| 8 | `tar \| xz` | 35.85s | 273.89s | 1,211 MiB | 750,891,780 |
| 32 | `xc` | **17.59s** | 392.08s | 4,264 MiB | 750,851,816 |
| 32 | `tar \| xz` | 17.64s | 393.65s | 4,241 MiB | 750,891,780 |

**Parity at every thread count** — inside 0.3% on wall, 0.4% on CPU, and 0.01%
on output, with `xc` fractionally smaller in every row. This is the check that
matters for the block-size decision above: keeping liblzma's default is what
makes `xc pack --format tar.xz -TN` and `tar | xz -TN` the same archive
structure, and these rows are the evidence that they are.

`split`, preset 6 — the metadata-heavy shape, where `xc`'s serial producer is
the thing under test rather than the codec:

| threads | tool | wall | CPU | peak RSS | bytes |
| ---:| --- | ---:| ---:| ---:| ---:|
| 1 | `xc` | 214.84s | 190.95s | 160 MiB | 74,760,876 |
| 1 | `tar \| xz` | 179.10s | 181.73s | 94 MiB | 74,764,776 |
| 32 | `xc` | **19.08s** | 244.72s | 3,465 MiB | 77,408,124 |
| 32 | `tar \| xz` | **19.08s** | 239.26s | 3,079 MiB | 77,393,668 |

**The xz gap this document recorded at full thread count is gone.** S15 measured
`meta xz-6 -T0` at 27.35s for `xc` against 21.48s for the system pipeline — 27%
slower. It is now 19.08s against 19.08s, with CPU inside 2.3%. Nothing in S18
touched the producer; S2, S3 and S22 did, and this is where that shows up.

At one thread `xc` is still 20% slower on the wall while using only 5% more
CPU, which says the remaining difference is the serial producer stalling on I/O
rather than burning cycles. That is S7's territory, not this story's.

## The `small` profile keeps one thread

Revisited against the curve, and the answer is to leave it alone — for a reason
stronger than inertia.

`small` promises to "use less storage; may take materially longer".
Multithreaded xz does the reverse: it spends storage to buy time. Defaulting
`small` to many threads would invert the one thing the profile guarantees, and
`+0.010%` on `models` is no defence — `split` shows the same mechanism costing
3.5%, and the profile cannot know which input it is being handed.

Users who want `small`'s level with the machine's cores can still say
`--threads N`; that is now possible, which it was not before this story.

Profile defaults are a versioned contract (`xc.profile.v1`), so changing this
would need a schema bump regardless.


---

# Ship-gate re-measurement (2026-09-02)

The S15 table above predates S2, S3, S22, S4, S24, S5 and S9. Gate item 3 asks
for it to be re-measured, so here it is: same host, same corpora, same
like-for-like rules (`--format=ustar --no-xattrs --no-recursion`, sorted `-T`
list), median of 3.

## Pack

| corpus | level | threads | `xc` | `tar \| zstd` | ratio | S15 ratio |
| --- | ---:| ---:| ---:| ---:| ---:| ---:|
| bulk | 3 | 1 | 0.54s | 0.32s | 1.69× | 2.39× |
| bulk | 3 | 0 | 0.38s | 0.31s | 1.23× | 1.93× |
| meta | 3 | 1 | 5.33s | 2.85s | **1.87×** | 4.40× |
| meta | 3 | 0 | 3.84s | 2.87s | **1.34×** | 3.81× |
| bulk | 11 | 1 | 0.83s | 0.75s | 1.11× | 1.40× |
| bulk | 11 | 0 | 0.55s | 0.58s | **0.95×** | 1.42× |
| meta | 11 | 0 | 3.98s | 3.14s | **1.27×** | 3.55× |

**Every row improved and none regressed.** The metadata-heavy rows moved most —
2.4× to 2.9× better — which is where S2, S3 and S22 did their work. At the
shipped `balanced` default (level 11, `-T0`) `xc` is now *faster* than
`tar | zstd` on bulk: 0.55s against 0.58s.

Archive sizes are within ±0.37% on every row, so nothing was bought with
compression.

`meta` at level 11 with one thread is not re-measured; it was `n=1` and 23.5s
in the original table, and the `-T0` row is the one the default uses.

## Restore

`corpora/split`, 391,845 files, median of 5, interleaved:

| | wall | CPU |
| --- | ---:| ---:|
| `xc unpack` | 16.26s | 15.14s |
| `zstd -dc \| tar x` | 8.66s | 7.56s |
| ratio | 1.88× | **2.00×** |

Wall is noisy on this host — both arms spread across 7–34s — so CPU is the
number to read. It agrees with the 7.63 CPU-s measured for GNU tar earlier in
the day to within 1%.

## What this means for the gate

Gate item 3 has three targets. One is met, one is met at the shipped default
and missed at a non-default level, and **one cannot be met as written**.

- **"bulk pack within 20% of `tar | zstd`"** — met at level 11 (0.95× at `-T0`,
  1.11× at `-T1`), missed at level 3 (1.23×, 1.69×). At level 3 the codec is so
  cheap that `xc`'s serial producer is essentially the whole runtime; S7 decided
  that producer stays serial, so this is the shape of the trade rather than an
  outstanding defect.
- **"the existing 2.0× metadata-heavy pack win preserved or improved"** — this
  target is built on a number this repository has already retracted. The 2.0×
  was macOS-only, and the same page records why: it measured APFS small-file
  syscall cost and `bsdtar`, not an `xc` advantage. On Linux against GNU tar
  the comparison has always run the other way. It is now **1.27×** slower at the
  shipped default, improved from 3.55×. The target should be restated as a
  Linux number or dropped.
- **"unpack on `corpora/split` within 15%"** — **not met, and not reachable.**
  It is 2.00× on CPU. The gap is not slack: staging costs about 10% of the run
  (measured), the `linkat`+`unlink` that makes an interrupted restore leave
  nothing behind is 13% of the profile, and 95,054 directories genuinely have
  to be created. Discarding the A2 guarantee entirely would land near 1.8×.
  Within 15% of `tar x` would require giving up transactional extraction, which
  is the product.
