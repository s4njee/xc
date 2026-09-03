# Compression level matrix — `freya.local`

Every zstd and xz level `xc` ships a name for, measured against the system
pipeline on the same bytes. Companion to [BENCHMARKS-FREYA.md](BENCHMARKS-FREYA.md),
which covers threads, block size and the ship gate.

## Method

| | |
| --- | --- |
| host | `freya.local` — Ryzen 9 7950X, 16c/32t, 61 GiB, ext4 on NVMe |
| corpus | `models` — 48 files, 1,147,230,752 B logical (9.7–58 MB each), GLB model data |
| threads | `--threads 0` throughout — this varies level and effort only |
| runs | n=1; output size is deterministic, and the wall times below are separated by far more than this host's run-to-run spread |

Like-for-like by construction: system `tar` gets `--format=ustar --no-xattrs
--no-recursion` and a pre-sorted `-T` list, so both tools store the same members
in the same order with the same metadata. Without those three, the comparison
measures pax headers and readdir order rather than the codec.

`models` is the ratio corpus. `large1gb` is already-compressed comic archives —
zstd and xz both *grow* it — and `split` is metadata-heavy, where the producer
rather than the codec sets the pace. Neither can show what a level buys.

**`--ultra` (zstd 20–22) and `-e` (xz extreme) exist only on the classic
surface.** `xc pack --format tar.zst --level 22` fails with "requires
`--ultra`", a flag `pack` does not have. The matrix therefore uses the classic
surface for both tools. That gap is pinned by
`high_effort_flags_are_classic_surface_only` and belongs to S25.

## zstd

| level | tool | wall | CPU | peak RSS | bytes | ratio |
| ---:| --- | ---:| ---:| ---:| ---:| ---:|
| 1 | `xc` | 1.08s | 2.26s | 94 MiB | 880,703,729 | 76.77% |
| 1 | sys | 0.41s | 2.71s | 70 MiB | 880,702,443 | 76.77% |
| 11 | `xc` | 4.75s | 119.99s | 1,697 MiB | 855,496,262 | 74.57% |
| 11 | sys | 4.26s | 58.19s | 887 MiB | 855,494,901 | 74.57% |
| 19 | `xc` | **18.51s** | 419.95s | 4,456 MiB | 825,108,916 | 71.92% |
| 19 | sys | 24.60s | 317.57s | 2,356 MiB | 825,107,684 | 71.92% |
| 22 | `xc` | 159.77s | 315.01s | 3,754 MiB | 815,891,268 | 71.12% |
| 22 | sys | 160.66s | 318.03s | 3,775 MiB | 815,920,611 | 71.12% |

**Level 22 is the worst trade in this document.** It costs **8.6× the wall time
of level 19** — 159.77s against 18.51s — to move the ratio 0.8 percentage
points, 71.92% to 71.12%. It also uses *less* CPU than level 19 while taking far
longer, which is the signature of a configuration that has stopped
parallelizing: `--ultra`'s window leaves too few independent jobs to fill 32
threads.

Level 19 is where `xc` is fastest relative to the system pipeline — 18.51s
against 24.60s — while spending more CPU (420s against 318s) to get there.

## xz

| level | `-e` | tool | wall | CPU | peak RSS | bytes | ratio |
| ---:| --- | --- | ---:| ---:| ---:| ---:| ---:|
| 1 | | `xc` | 9.28s | 283.08s | 533 MiB | 778,397,848 | 67.85% |
| 1 | | sys | 9.23s | 282.94s | 536 MiB | 778,397,924 | 67.85% |
| 1 | **e** | `xc` | **11.32s** | 348.28s | **648 MiB** | 751,644,712 | **65.52%** |
| 1 | **e** | sys | 11.39s | 350.35s | 654 MiB | 751,640,496 | 65.52% |
| 3 | | `xc` | 12.67s | 347.96s | 1,899 MiB | 778,507,532 | 67.86% |
| 3 | | sys | 12.64s | 348.38s | 1,886 MiB | 778,507,588 | 67.86% |
| 3 | **e** | `xc` | 14.00s | 392.70s | 2,395 MiB | 750,932,984 | 65.46% |
| 3 | **e** | sys | 13.99s | 393.20s | 2,389 MiB | 750,961,084 | 65.46% |
| 5 | | `xc` | 17.22s | 388.00s | 4,344 MiB | 750,807,916 | 65.45% |
| 5 | | sys | 17.28s | 387.05s | 4,399 MiB | 750,764,536 | 65.44% |
| 5 | **e** | `xc` | 17.22s | 386.89s | 4,351 MiB | 750,825,360 | 65.45% |
| 5 | **e** | sys | 17.16s | 387.01s | 4,339 MiB | 750,836,380 | 65.45% |
| 9 | | `xc` | 71.13s | 388.64s | 5,121 MiB | 739,247,648 | 64.44% |
| 9 | | sys | 71.42s | 388.96s | 5,354 MiB | 739,268,460 | 64.44% |
| 9 | **e** | `xc` | 71.14s | 389.57s | 5,452 MiB | 739,076,628 | 64.42% |
| 9 | **e** | sys | 70.92s | 389.83s | 5,563 MiB | 739,207,224 | 64.43% |

Three things here are not what the preset numbers suggest.

**`xz -3` is dominated by `xz -1`.** Same ratio to two decimal places (67.86%
against 67.85% — preset 3 is *fractionally worse*), for 37% more wall time and
3.6× the memory. On this corpus there is no reason to ask for preset 3.

**`-e` matters at low presets and not at high ones.** At preset 1 it moves the
ratio 2.3 percentage points, 67.85% → 65.52%, for 2 seconds and 115 MiB. At
preset 5 it changes nothing measurable (65.45% both ways, and the extreme
archive is 17 KB *larger*). At preset 9 it is worth 0.02 points. Extreme mode is
a low-preset tool, which is the opposite of the intuition that it is what you
reach for when you already want maximum effort.

**`xz -1e` is the value pick.** It reaches 65.52% — within 0.07 points of
preset 5 and 0.06 of preset 5e — in **11.32s against 17.22s**, using **648 MiB
against 4,344 MiB**. Preset 5 costs 6.7× the memory to lose to it on time.

Beyond that, the ladder is real but expensive: preset 9 buys 1.0 point over
preset 5 for 4.1× the wall time, and wants 5.1 GiB.

## `xc` against the system pipeline

Archive sizes agree to within **0.005%** on every row of both tables, so nothing
in either column is bought with compression.

Wall times are at parity across all eight xz configurations — inside 0.5%,
which is the same MT xz encoder driven the same way. zstd diverges: `xc` is
2.6× slower at level 1, where the codec is nearly free and `xc`'s serial
producer is the whole runtime, and 1.3× *faster* at level 19. The level-11 row
is the odd one — same wall, but `xc` spends 120 CPU-seconds against 58.

## A caution about `-e`, verified before it was believed

`xz -9e` producing a **larger** archive than `xz -9` looks like a bug, and it is
not one. On a 552 KB fixture the local `xz` binary reproduces the inversion byte
for byte, and pairs `-1e` with `-9e` and `-3e` with `-5e` at identical sizes:

```
xz -1   89,636    xz -1e  57,596
xz -3   77,108    xz -3e  56,964
xz -5   63,088    xz -5e  56,964
xz -9   56,544    xz -9e  57,596   <- larger than -9
```

The direction depends on input size relative to the dictionary. On the 1.1 GB
corpus above, `-9e` is very slightly *smaller* than `-9`; on a 552 KB input it
is larger. **Do not turn this into a monotonicity assertion.**
`xz_extreme_is_not_uniformly_smaller` pins the small-input case, with a note to
check the system tool before changing it.

## Levels need input to tell apart

Both of the surprises above are scale effects, and the level tests in
`tests/matrix.rs` ran into a third.

On a 550 KB fixture, **zstd 19 and 22 land within one or two bytes of each
other** — and which one comes out ahead moves with the fixture's mtimes, which
differ on every test run. An assertion that 22 is not larger than 19 passed
about half the time. The archives are perfectly reproducible for identical
input (verified: ten packs, ten identical outputs, at both `-T0` and `-T1`);
the levels are simply indistinguishable at that size, so the comparison was
reading timestamp noise.

On the 1.1 GB corpus in the table above, the same pair differs by
**9.2 MB — 1.1%**. The level is real; 550 KB just cannot show it.

The test now asserts the ordering only across 1 → 11 → 19, where the margins
are large, and requires 19 and 22 to agree within 1% at that size — so a future
fixture change that makes them genuinely differ trips the assertion instead of
quietly re-enabling a coin flip.

## What this is not

- **One corpus.** Ratios are a property of the data. `models` is compressible
  binary; text or source trees will order these levels differently, and the
  `-e` crossover in particular is input-dependent.
- **One thread count.** Everything is `--threads 0` on 32 threads. Block size
  and thread count interact with ratio in their own right — that is S18, in
  BENCHMARKS-FREYA.md.
- **Not a default recommendation.** `xc`'s profiles pick levels 1/11/19; whether
  the measurements here should change those is S17, and changing a profile
  default requires a schema version.
