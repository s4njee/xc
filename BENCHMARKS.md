# Benchmark results

## `csearchv2` full-tree zstd baseline

Measured on `freya.local` (AMD Ryzen 9 7950X, 16 physical / 32 logical
cores), using the complete `/home/sanjee/bench-csearchv2-20260829` copy:
Total source filesize: 11,194,131,580 logical bytes (10.425 GiB) across
1,322,214 regular files.

Configuration: `xc bench --format json --zstd --levels 3,11,19 --threads 0
--reps 1 --warmup 0 --source-mode warm --stats`. The source was warmed
outside the timed region; scratch output was written to `tmpfs`. These are
single-run exploratory measurements, not regression-gate baselines.

| zstd level | elapsed | total compressed filesize | compression ratio | peak memory (RSS) | CPU used |
|---:|---:|---:|---:|---:|---:|
| `-3` | 31.318 s | 2,831,748,616 B | 3.953x | 1.22 GiB | 1.289 cores |
| `-11` | 35.661 s | 2,620,533,436 B | 4.272x | 2.12 GiB | 3.329 cores |
| `-19` | 190.004 s | 2,537,795,991 B | 4.411x | 5.77 GiB | 21.981 cores |

The CPU column is average CPU efficiency, `(user + system CPU time) / wall
time`, so it represents average cores occupied. The compression-only rows are
`UNVERIFIED` because no decompression round-trip was run.

Environment: `xc` 0.1.0 release build, zstd 1.5.7, CachyOS 7.1.1-2-cachyos,
x86_64, approximately 64 GiB RAM. The copied build has no Git metadata, so
the recorded Git SHA is `unknown`.

## `csearchv2` zstd thread sweep

Measured on `freya.local` using the same source tree and methodology as the
zstd baseline. Thread counts are `4,8,16,24,32`; each level is run separately
so file-sink scratch archives fit in `tmpfs`. Each row is one measured run
with `--warmup 0 --source-mode warm --stats`.

| zstd level | threads | elapsed | total compressed filesize | compression ratio | peak memory (RSS) | CPU used |
|---:|---:|---:|---:|---:|---:|---:|
| `-3` | 4 | 31.247 s | 2,831,748,616 B | 3.953x | 0.99 GiB | 1.287 cores |
| `-3` | 8 | 31.135 s | 2,831,748,616 B | 3.953x | 1.04 GiB | 1.290 cores |
| `-3` | 16 | 31.023 s | 2,831,748,616 B | 3.953x | 1.11 GiB | 1.289 cores |
| `-3` | 24 | 31.094 s | 2,831,748,616 B | 3.953x | 1.18 GiB | 1.291 cores |
| `-3` | 32 | 31.001 s | 2,831,748,616 B | 3.953x | 1.24 GiB | 1.288 cores |
| `-11` | 4 | 38.863 s | 2,620,533,436 B | 4.272x | 1.18 GiB | 2.865 cores |
| `-11` | 8 | 36.339 s | 2,620,533,436 B | 4.272x | 1.37 GiB | 3.205 cores |
| `-11` | 16 | 35.997 s | 2,620,533,436 B | 4.272x | 1.67 GiB | 3.285 cores |
| `-11` | 24 | 78.483 s | 2,620,533,436 B | 4.272x | 1.83 GiB | 1.359 cores |
| `-11` | 32 | 47.892 s | 2,620,533,436 B | 4.272x | 1.95 GiB | 2.370 cores |
| `-19` | 4 | 668.711 s | 2,537,795,991 B | 4.411x | 1.60 GiB | 3.724 cores |
| `-19` | 8 | 412.674 s | 2,537,795,991 B | 4.411x | 2.08 GiB | 6.440 cores |
| `-19` | 16 | 263.093 s | 2,537,795,991 B | 4.411x | 3.15 GiB | 11.423 cores |
| `-19` | 24 | 207.527 s | 2,537,795,991 B | 4.411x | 4.06 GiB | 16.462 cores |
| `-19` | 32 | 197.102 s | 2,537,795,991 B | 4.411x | 4.99 GiB | 18.852 cores |

CPU used is average CPU efficiency, `(user + system CPU time) / wall time`.
Compression-only rows are `UNVERIFIED` because no decompression round-trip
was run. The `-11 -T24` row is a conspicuous single-run slowdown and should
be treated as observed variance until repeated.

## `csearchv2` full-tree XZ baseline

Measured on the same freya host and source tree, using the XZ container
(`tar.xz`) with `--threads 32`:
`xc bench --format json --xz --levels 0,5,9 --threads 32 --reps 1
--warmup 0 --source-mode warm --stats`. The source was warmed outside the
timed region. These are single-run exploratory measurements, not
regression-gate baselines.

| XZ level | elapsed | total compressed filesize | compression ratio | peak memory (RSS) | CPU used |
|---:|---:|---:|---:|---:|---:|
| `-0` | 37.256 s | 2,978,373,776 B | 3.758x | 1.06 GiB | 9.248 cores |
| `-5` | 84.486 s | 2,605,983,880 B | 4.296x | 5.72 GiB | 23.326 cores |
| `-9` | 209.971 s | 2,521,154,292 B | 4.440x | 28.53 GiB | 12.924 cores |

The CPU column is average CPU efficiency, `(user + system CPU time) / wall
time`, so it represents average cores occupied. The compression-only rows are
`UNVERIFIED` because no decompression round-trip was run. XZ used liblzma's
native multithreaded encoder; unlike the 7z path, it encoded the directory as
one tar stream, allowing multiple independent XZ blocks to run concurrently.

## `csearchv2` XZ thread sweep

Measured on `freya.local` using the same source tree and methodology as the
XZ baseline. Thread counts are `4,8,16,24,32`; each level is run separately
so file-sink scratch archives fit in `tmpfs`. Each row is one measured run
with `--warmup 0 --source-mode warm --stats`.

| XZ level | threads | elapsed | total compressed filesize | compression ratio | peak memory (RSS) | CPU used |
|---:|---:|---:|---:|---:|---:|---:|
| `-0` | 4 | 80.950 s | 2,978,373,776 B | 3.758x | 0.92 GiB | 3.681 cores |
| `-0` | 8 | 55.811 s | 2,978,373,776 B | 3.758x | 0.94 GiB | 5.543 cores |
| `-0` | 16 | 44.405 s | 2,978,373,776 B | 3.758x | 0.98 GiB | 7.232 cores |
| `-0` | 24 | 40.476 s | 2,978,373,776 B | 3.758x | 1.02 GiB | 8.113 cores |
| `-0` | 32 | 39.069 s | 2,978,373,776 B | 3.758x | 1.06 GiB | 8.950 cores |
| `-5` | 4 | 346.007 s | 2,605,983,880 B | 4.296x | 1.53 GiB | 3.933 cores |
| `-5` | 8 | 200.419 s | 2,605,983,880 B | 4.296x | 2.11 GiB | 7.437 cores |
| `-5` | 16 | 122.747 s | 2,605,983,880 B | 4.296x | 3.02 GiB | 13.681 cores |
| `-5` | 24 | 99.273 s | 2,605,983,880 B | 4.296x | 4.11 GiB | 18.933 cores |
| `-5` | 32 | 159.501 s | 2,605,983,880 B | 4.296x | 5.21 GiB | 11.433 cores |
| `-9` | 4 | 495.531 s | 2,521,154,292 B | 4.440x | 4.40 GiB | 3.905 cores |
| `-9` | 8 | 312.209 s | 2,521,154,292 B | 4.440x | 7.99 GiB | 6.782 cores |
| `-9` | 16 | 223.528 s | 2,521,154,292 B | 4.440x | 13.90 GiB | 10.603 cores |
| `-9` | 24 | 217.847 s | 2,521,154,292 B | 4.440x | 16.21 GiB | 11.179 cores |
| `-9` | 32 | 221.896 s | 2,521,154,292 B | 4.440x | 17.33 GiB | 10.955 cores |

CPU used is average CPU efficiency, `(user + system CPU time) / wall time`.
Compression-only rows are `UNVERIFIED` because no decompression round-trip
was run. The `-5 -T32` row is a conspicuous single-run slowdown and should be
treated as observed variance until repeated.

## `cb7` full-tree zstd baseline

Measured on `freya.local` (AMD Ryzen 9 7950X, 16 physical / 32 logical
cores), using the complete `/home/sanjee/bench-cb7-20260829` copy:
Total source filesize: 5,899,958,902 logical bytes (5.495 GiB) across
59,311 regular files, 10,872 directories, and 3,310 links.

Configuration: `xc bench --format json --zstd --levels 3,11,19 --threads 0
--reps 1 --warmup 0 --source-mode warm --stats`. The source was warmed
outside the timed region; scratch output was written to `tmpfs`. These are
single-run exploratory measurements, not regression-gate baselines.

| zstd level | elapsed | total compressed filesize | compression ratio | peak memory (RSS) | CPU used |
|---:|---:|---:|---:|---:|---:|
| `-3` | 4.933 s | 1,537,720,594 B | 3.837x | 0.38 GiB | 3.153 cores |
| `-11` | 15.805 s | 1,361,137,751 B | 4.335x | 1.59 GiB | 22.311 cores |
| `-19` | 74.961 s | 1,183,926,786 B | 4.983x | 4.12 GiB | 25.300 cores |

The CPU column is average CPU efficiency, `(user + system CPU time) / wall
time`, so it represents average cores occupied. The compression-only rows are
`UNVERIFIED` because no decompression round-trip was run. The copied build has
no Git metadata, so the recorded Git SHA is `unknown`.

## `cb7` zstd thread/repetition sweep

Measured on `freya.local` using the same source and file-sink methodology as
the zstd baseline. Thread counts are `4,8,16,24,32`; each level is run in a
separate invocation with 3 measured repetitions and no warmup. Values below
are mean ± MAD across the three repetitions. Compressed size and ratio are
identical across repetitions and are shown once.

| zstd level | threads | elapsed mean ± MAD | total compressed filesize | compression ratio | peak RSS mean ± MAD | CPU mean ± MAD |
|---:|---:|---:|---:|---:|---:|---:|
| `-3` | 4 | 5.063 ± 0.040 s | 1,537,720,594 B | 3.837x | 0.32 ± 0.09 GiB | 3.080 ± 0.018 cores |
| `-3` | 8 | 4.922 ± 0.038 s | 1,537,720,594 B | 3.837x | 0.34 ± 0.07 GiB | 3.152 ± 0.022 cores |
| `-3` | 16 | 4.926 ± 0.065 s | 1,537,720,594 B | 3.837x | 0.36 ± 0.05 GiB | 3.154 ± 0.023 cores |
| `-3` | 24 | 4.849 ± 0.076 s | 1,537,720,594 B | 3.837x | 0.38 ± 0.03 GiB | 3.182 ± 0.032 cores |
| `-3` | 32 | 4.821 ± 0.033 s | 1,537,720,594 B | 3.837x | 0.41 ± 0.01 GiB | 3.173 ± 0.035 cores |
| `-11` | 4 | 28.799 ± 0.058 s | 1,361,137,751 B | 4.335x | 1.22 ± 0.46 GiB | 3.909 ± 0.009 cores |
| `-11` | 8 | 20.632 ± 0.311 s | 1,361,137,751 B | 4.335x | 1.29 ± 0.39 GiB | 6.855 ± 0.057 cores |
| `-11` | 16 | 15.991 ± 0.026 s | 1,361,137,751 B | 4.335x | 1.41 ± 0.27 GiB | 12.222 ± 0.055 cores |
| `-11` | 24 | 15.692 ± 0.078 s | 1,361,137,751 B | 4.335x | 1.55 ± 0.13 GiB | 16.882 ± 0.057 cores |
| `-11` | 32 | 15.923 ± 0.090 s | 1,361,137,751 B | 4.335x | 1.69 ± 0.03 GiB | 22.143 ± 0.027 cores |
| `-19` | 4 | 287.894 ± 10.897 s | 1,183,926,786 B | 4.983x | 3.01 ± 1.14 GiB | 3.826 ± 0.041 cores |
| `-19` | 8 | 175.385 ± 2.138 s | 1,183,926,786 B | 4.983x | 3.18 ± 0.97 GiB | 7.093 ± 0.077 cores |
| `-19` | 16 | 104.410 ± 2.595 s | 1,183,926,786 B | 4.983x | 3.51 ± 0.64 GiB | 13.246 ± 0.072 cores |
| `-19` | 24 | 83.277 ± 2.358 s | 1,183,926,786 B | 4.983x | 3.83 ± 0.32 GiB | 18.954 ± 0.505 cores |
| `-19` | 32 | 76.585 ± 0.775 s | 1,183,926,786 B | 4.983x | 4.15 ± 0.00 GiB | 24.064 ± 0.106 cores |

Compression-only rows are `UNVERIFIED` because no decompression round-trip
was run. MAD is median absolute deviation around the median of each metric.

## `cb7` XZ thread/repetition sweep

Measured on `freya.local` using the same source and file-sink methodology as
the XZ baseline. Thread counts are `4,8,16,24,32`; each level is run in a
separate invocation with 3 measured repetitions and no warmup. Values below
are mean ± MAD across the three repetitions. Compressed size and ratio are
identical across repetitions and are shown once.

| XZ level | threads | elapsed mean ± MAD | total compressed filesize | compression ratio | peak RSS mean ± MAD | CPU mean ± MAD |
|---:|---:|---:|---:|---:|---:|---:|
| `-0` | 4 | 31.937 ± 0.344 s | 1,477,024,724 B | 3.994x | 0.17 ± 0.05 GiB | 4.057 ± 0.005 cores |
| `-0` | 8 | 16.955 ± 0.023 s | 1,477,024,724 B | 3.994x | 0.18 ± 0.04 GiB | 7.771 ± 0.013 cores |
| `-0` | 16 | 9.775 ± 0.037 s | 1,477,024,724 B | 3.994x | 0.19 ± 0.03 GiB | 14.053 ± 0.053 cores |
| `-0` | 24 | 8.279 ± 0.019 s | 1,477,024,724 B | 3.994x | 0.21 ± 0.02 GiB | 19.127 ± 0.006 cores |
| `-0` | 32 | 7.633 ± 0.042 s | 1,477,024,724 B | 3.994x | 0.23 ± 0.00 GiB | 22.610 ± 0.155 cores |
| `-5` | 4 | 251.354 ± 23.234 s | 1,128,601,504 B | 5.228x | 3.10 ± 1.22 GiB | 3.970 ± 0.012 cores |
| `-5` | 8 | 129.686 ± 1.823 s | 1,128,601,504 B | 5.228x | 3.30 ± 1.03 GiB | 7.914 ± 0.007 cores |
| `-5` | 16 | 75.019 ± 1.582 s | 1,128,601,504 B | 5.228x | 3.65 ± 0.68 GiB | 15.390 ± 0.048 cores |
| `-5` | 24 | 58.566 ± 3.329 s | 1,128,601,504 B | 5.228x | 3.99 ± 0.34 GiB | 22.657 ± 0.279 cores |
| `-5` | 32 | 59.296 ± 6.217 s | 1,128,601,504 B | 5.228x | 4.32 ± 0.00 GiB | 24.756 ± 2.465 cores |
| `-9` | 4 | 273.158 ± 2.312 s | 916,524,756 B | 6.437x | 17.02 ± 6.65 GiB | 3.921 ± 0.011 cores |
| `-9` | 8 | 165.957 ± 0.730 s | 916,524,756 B | 6.437x | 18.19 ± 5.48 GiB | 7.213 ± 0.005 cores |
| `-9` | 16 | 108.369 ± 1.944 s | 916,524,756 B | 6.437x | 20.42 ± 3.24 GiB | 12.993 ± 0.029 cores |
| `-9` | 24 | 97.899 ± 1.502 s | 916,524,756 B | 6.437x | 22.59 ± 1.07 GiB | 17.835 ± 0.371 cores |
| `-9` | 32 | 84.307 ± 0.527 s | 916,524,756 B | 6.437x | 23.70 ± 0.04 GiB | 22.769 ± 0.124 cores |

Compression-only rows are `UNVERIFIED` because no decompression round-trip
was run. MAD is median absolute deviation around the median of each metric.

## `cb7` full-tree XZ baseline

Measured on the same freya host and source tree, using the XZ container
(`tar.xz`) with `--threads 32`:
`xc bench --format json --xz --levels 0,5,9 --threads 32 --reps 1
--warmup 0 --source-mode warm --stats`. The source was warmed outside the
timed region. These are single-run exploratory measurements, not
regression-gate baselines.

| XZ level | elapsed | total compressed filesize | compression ratio | peak memory (RSS) | CPU used |
|---:|---:|---:|---:|---:|---:|
| `-0` | 7.778 s | 1,477,024,724 B | 3.994x | 0.22 GiB | 22.341 cores |
| `-5` | 47.290 s | 1,128,601,504 B | 5.228x | 4.33 GiB | 29.396 cores |
| `-9` | 85.678 s | 916,524,756 B | 6.437x | 24.10 GiB | 22.668 cores |

The CPU column is average CPU efficiency, `(user + system CPU time) / wall
time`, so it represents average cores occupied. The compression-only rows are
`UNVERIFIED` because no decompression round-trip was run. XZ used liblzma's
native multithreaded encoder over one tar stream.

## `cb7` full-tree XZ extreme baseline

Measured on the same freya host and source tree with XZ extreme mode enabled:
`xc bench --format json --xz -e --levels 0,5,9 --threads 32 --reps 1
--warmup 0 --source-mode warm --stats`. The source was warmed outside the
timed region. These are single-run exploratory measurements, not
regression-gate baselines.

| XZ level | elapsed | total compressed filesize | compression ratio | peak memory (RSS) | CPU used |
|---:|---:|---:|---:|---:|---:|
| `-0 -e` | 43.952 s | 1,353,692,380 B | 4.358x | 0.26 GiB | 31.189 cores |
| `-5 -e` | 64.687 s | 1,111,714,000 B | 5.307x | 4.11 GiB | 29.581 cores |
| `-9 -e` | 105.661 s | 909,858,376 B | 6.484x | 24.51 GiB | 23.672 cores |

The CPU column is average CPU efficiency, `(user + system CPU time) / wall
time`, so it represents average cores occupied. The compression-only rows are
`UNVERIFIED` because no decompression round-trip was run. `-e` maps to
liblzma's `PRESET_EXTREME` flag and is XZ-only.

## zstd ultra level 22

Measured on `freya.local` with `--ultra --level 22 --threads 0` (all logical
cores), one measured run per corpus, warm source, and `tmpfs` scratch output.
These are single-run exploratory measurements and are `UNVERIFIED` because
no decompression round-trip was run.

| corpus | elapsed | total compressed filesize | compression ratio | peak memory (RSS) | CPU used |
|---|---:|---:|---:|---:|---:|
| `csearchv2` | 927.340 s | 2,465,767,481 B | 4.540x | 23.85 GiB | 12.034 cores |
| `cb7` | 269.895 s | 881,684,872 B | 6.692x | 13.68 GiB | 7.288 cores |

CPU used is average CPU efficiency, `(user + system CPU time) / wall time`.

## `csearchv2/congress` zstd sweep on `orion.local`

Measured on `orion.local` (ARM Cortex-A76, 4 physical / 4 logical cores),
using `/root/csearchv2/congress`: 11,191,628,335 logical bytes across
1,322,185 regular files. Configuration: `xc bench --format json --zstd
--levels 3,11,19 --threads 0 --reps 1 --warmup 0 --source-mode warm --stats
/corpus`. The source was pre-read outside the timed region; scratch output
used the container's `overlayfs` filesystem. These are single-run exploratory
measurements, not regression-gate baselines.

| zstd level | elapsed | compression ratio | peak memory (RSS) | CPU used |
|---:|---:|---:|---:|---:|
| `-3` | 175.160 s | 3.953x | 700 MiB | 0.779 cores |
| `-11` | 306.632 s | 4.271x | 0.87 GiB | 2.698 cores |
| `-19` | 1889.828 s | 4.411x | 1.34 GiB | 3.756 cores |

The CPU column is average CPU efficiency, `(user + system CPU time) / wall
time`, so it represents average cores occupied. The compression-only rows are
`UNVERIFIED` because no decompression round-trip was run. `xc` 0.1.0 was
built natively on `orion` as a release build with zstd 1.5.7; the build SHA is
`unknown`.

## `cb7` full-tree zstd sweep on `orion.local`

Measured on `orion.local` (ARM Cortex-A76, 4 physical / 4 logical cores),
using `/root/cb7`: 5,899,958,902 logical bytes across 59,311 regular files,
10,872 directories, and 3,310 links. Configuration: `xc bench --format json
--zstd --levels 3,11,19 --threads 0 --reps 1 --warmup 0 --source-mode warm
--stats /corpus`. The source was pre-read outside the timed region; scratch
output used the container's `overlayfs` filesystem. These are single-run
exploratory measurements, not regression-gate baselines.

| zstd level | elapsed | total compressed filesize | compression ratio | peak memory (RSS) | CPU used |
|---:|---:|---:|---:|---:|---:|
| `-3` | 60.082 s | 1,539,593,626 B | 3.832x | 0.16 GiB | 3.423 cores |
| `-11` | 302.221 s | 1,361,813,241 B | 4.332x | 0.33 GiB | 3.798 cores |
| `-19` | 820.134 s | 1,183,805,169 B | 4.984x | 0.73 GiB | 3.878 cores |

The CPU column is average CPU efficiency, `(user + system CPU time) / wall
time`, so it represents average cores occupied. The compression-only rows are
`UNVERIFIED` because no decompression round-trip was run. `xc` 0.1.0 was
built natively on `orion` as a release build with zstd 1.5.7; the build SHA is
`unknown`.
