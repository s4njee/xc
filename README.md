# xc(1)

## NAME

**xc** — pack, inspect, check, and safely unpack archives

## SYNOPSIS

```
xc pack <SOURCE>... [DEST] [OPTIONS]
xc unpack <ARCHIVE> [OPTIONS]
xc check <ARCHIVE> [OPTIONS]
xc info <ARCHIVE> [OPTIONS]
xc list <ARCHIVE> [OPTIONS]
xc bench [PATH]... [OPTIONS]
xc backup [PATH]... [OPTIONS] [COMMAND]
xc restore <BACKUP> [DEST_DIR] [OPTIONS]
```

Classic (codec-first) surface:

```
xc [OPTIONS] <SOURCE>... <DEST>       # create (default)
xc -x [OPTIONS] <ARCHIVE> [DEST_DIR]  # extract
xc -l [OPTIONS] <ARCHIVE>             # list
xc -t [OPTIONS] <ARCHIVE>             # test: decode, verify, discard
```

## DESCRIPTION

**xc** is a single front end over zstd, gzip, bzip2, xz, tar, 7z, and ZIP with
one argument surface, so you stop remembering which tool wants `-T0`, which
wants `-mmt`, and which needs `-cf` in the right order.

There are two surfaces over the same engine. The **job commands** (`pack`,
`unpack`, `check`, `info`, `list`) name an outcome and pick a codec for you.
The **classic flags** (`-c`, `-x`, `-l`, `-t` plus `--zstd`, `--xz`, `--level`,
`--threads`, …) stay available whenever a job has a specific interoperability
requirement.

`xc` is a *new* front end, not a GNU tar drop-in, and it does not guess when a
guess could destroy something. A single positional argument in the classic
surface is always an error, with the disambiguation spelled out. If the path
looks like an archive — by suffix or by magic bytes — `xc` reports the
invocation as ambiguous and prints both readings:

```
$ xc a.tar.zst
xc: ambiguous one-path invocation 'a.tar.zst': it could be an archive to unpack or a source to pack
  unpack: `xc unpack a.tar.zst`
  pack:   `xc pack a.tar.zst --output a.tar.zst-copy.tar.zst`
```

If it does not look like an archive, the destination is simply missing:

```
$ xc src
xc: missing destination (the last argument is the archive to write)
  did you mean `xc pack src`?
```

Both exit 1. Use the job commands, or give the classic surface an explicit mode
and destination.

**stdout/stderr contracts.** stdout carries only data a caller would pipe:
archive bytes when writing to `-`, member listings, and JSON. Progress, the
`--stats` summary, warnings, prompts and errors all go to stderr, so
`xc list a.tar.zst | grep …` and `xc -c … > a.tar.zst` stay clean under any
verbosity. Password inputs are never echoed and never appear in either stream —
`--password-prompt` reads without echo, and the other three sources read from a
file, an environment variable, or an inherited descriptor.

**Safe defaults.** `unpack` restores a lone top-level folder as itself, and
otherwise restores beside the archive into an isolated
directory rather than into the current one. Existing paths are kept, not
clobbered. Extraction stages into a temporary tree and commits transactionally,
so an interrupted run does not leave a half-restored directory. Create fails
closed if a requested source cannot be read or changes during the walk. Paths
that escape the destination (absolute paths, `..` traversal, symlink tricks)
are refused.

## INSTALL

```bash
cargo install --path .
```

Requires a recent stable Rust toolchain (edition 2024).

## COMMANDS

### xc pack

Pack `SOURCE...` into an archive, defaulting to `tar.zst` with the `balanced`
profile. A final positional path carrying a recognized archive suffix is used as
the destination; otherwise the destination is derived from the single source
name, or from the current directory name when there are several sources.

| Option | Meaning |
| --- | --- |
| `--output <PATH>` | Destination for a name without a recognized archive suffix |
| `--profile <PROFILE>` | `fast`, `balanced` (default), `small`, or `portable` |
| `--format <FORMAT>` | Explicit format; otherwise the suffix or profile decides |
| `--explain` | Print the resolved profile, format, level, threads, metadata policy |
| `--level <N>` | Override the profile's compression level |
| `--threads <N>` | Worker threads; `0` = one per logical core |
| `--exclude <GLOB>` | Exclude glob (repeatable) |
| `-f`, `--force` | Permit replacing an existing *explicit* output archive |
| `--dry-run` | Print the inferred plan without writing |
| `-q`, `--quiet` | Errors only, no progress bar |
| `-v`, `--verbose` | Per-entry logging; repeat for sizes |

Derived destinations are never overwritten — `--force` only applies to a
destination you named yourself.

### xc unpack

Restore an archive beside it: a lone top-level folder comes back as itself,
anything else lands in an isolated directory named after the archive's stem.

| Option | Meaning |
| --- | --- |
| `--output <DIR>` | Restore destination (conflicts with `--here`) |
| `--here` | Restore into the current directory instead |
| `--dry-run` | Print the inferred plan without writing |
| `-q`, `--quiet` | Errors only, no progress bar |

### xc check

Decode and validate an archive completely, writing nothing. `--json` emits the
stable verification result; `-q` limits output to errors.

### xc info

Report archive contents and metadata without extracting. Takes `-` for stdin,
`--format <FORMAT>` for stdin or extensionless input, and `--json` for the
versioned machine-readable schema.

### xc list

List members. `--format names` (default), `long`, or `json`. Use
`--archive-format <FORMAT>` for stdin or extensionless input.

### xc bench

Benchmark compression with measurement in Rust. Accepts source `PATH`s or a
deterministic built-in corpus.

| Option | Meaning |
| --- | --- |
| `--corpus <NAME>` | `many-small`, `few-large`, `mixed`, `incompressible`, `highly-compressible`, `source-tree` |
| `--seed <N>` | Seed for corpus generation (default `1592614637`) |
| `--corpus-size <BYTES>`, `--corpus-files <N>` | Override corpus shape |
| `--keep-corpus` | Preserve the generated corpus and scratch directory |
| `--levels <LIST>` | Sweep levels: `1,3,9,19` or `1..19` or `1..19:2` |
| `--codecs <LIST>` | Sweep codecs: `zstd,xz,gzip,7z,tar` (full cross product) |
| `--threads <N\|LIST>` | Single count or sweep list `1,2,4,0` (default `0`) |
| `--buf-sizes <LIST>` | Sweep buffer sizes: `64k,256k,1M,4M` |
| `--compare <LIST>` | Compare external binaries: `zstd,tar+zstd,7zz,xz` |
| `--direction <DIR>` | `compress` (default), `decompress`, or `both` (verifies the round trip) |
| `--source-mode <MODE>` | `cold` (no pre-read), `warm` (default), `memory` (preload, 512 MiB max) |
| `--reps <N>` | Measured reps; the median is the headline (default `5`) |
| `--warmup <N>` | Warmup runs excluded from statistics (default `3`) |
| `--time-budget <DUR>` | e.g. `10s`, `500ms`, `2m`; reduces reps and says so per row |
| `--format <FORMAT>` | `table` (default), `json`, `csv`, `markdown`, `html` |
| `--sort <SORT>` | `ratio`, `speed` (default), or `rss` |
| `--sink <SINK>` | Discard output while counting bytes and checksumming |
| `--no-bracket` | Disable the automatic first/last control arms |
| `--output <FILE>` | Append results to a file instead of stdout |
| `--keep` | Keep the scratch archive |

Codec selection (`--zstd`, `--gzip`, `--bzip2`, `--xz`, `--7z`, `--tar`),
`--level`, `--long`, `--ultra`, `-e`, `--fast`, `--exclude`, `--exclude-from`,
`--dereference`, `--buf-size`, and `--stats` behave as in the classic surface.
`--json` is a compatibility alias for `--format json`.

### xc backup

Create and manage named backup records. Bare `xc backup SOURCE... DEST` creates
a record; with a subcommand, the positional is the thing being managed.

| Option | Meaning |
| --- | --- |
| `--label <LABEL>` | Human-readable label stored in the descriptor |
| `--format <FORMAT>` | Record archive format (default `tar.zst`) |
| `--level <N>`, `--threads <N>` | Passed to the archive writer |
| `--incremental <BASE>` | Use a verified descriptor as the parent of a delta record |
| `--full` | Force a complete archive even where a delta would be selected |
| `--snapshot <MODE>` | `off` (default), `auto` (falls back to live filesystems), `required` (refuses fallback) |
| `--pre-hook <JSON_ARGV>` | e.g. `["sqlite3","db",".backup"]`; no shell is invoked |
| `--post-hook <JSON_ARGV>` | Same form, run after capture |
| `--allow-hook-mutation` | Explicitly permit hooks to mutate live source trees |
| `--exclude <GLOB>`, `--exclude-from <FILE>` | Source exclusion |
| `--manifest-signing-key <FILE>` | Sign the embedded manifest |
| `--password-*` | As in the classic surface; never stored in the descriptor |
| `--dry-run`, `--json` | Validate only / emit the versioned schema |

Subcommands:

| Command | Purpose |
| --- | --- |
| `backup list <ROOT>` | List validated records |
| `backup find <ROOT> <PATH>` | Find members across validated records |
| `backup verify <BACKUP>` | Verify a record and its dependencies |
| `backup drill <BACKUP>` | Restore into an isolated temp destination and compare |
| `backup prune <ROOT>` | Retention: `--keep-last`, `--daily`, `--weekly`, `--monthly`, `--older-than <SECONDS>`, `--label`, `--break-lock` |
| `backup push <BACKUP> <DESTINATION>` | Transfer a complete record to a `file://` or `ssh://` store |
| `backup reconcile <LOCAL_ROOT> <DESTINATION>` | Compare inventories; deletes nothing |
| `backup store <BACKUP> <STORE_ROOT>` | Import a chain into a content-addressed store (`--chunk-size`, `--key-file`) |
| `backup store-gc <STORE_ROOT>` | Garbage-collect unreferenced objects |
| `backup store-migrate <SRC> <DEST>` | Transactionally migrate a store (`--chunk-size` rechunks) |
| `backup store-restore <RECORD> <STORE_ROOT> [DEST_DIR]` | Restore after validating objects |
| `backup store-compact <STORE_ROOT>` | Compact referenced objects into a verified pack |

Every subcommand accepts `--json`. `--key-file` supplies the secret for
AES-256-GCM store objects.

### xc restore

Restore a named backup record.

| Option | Meaning |
| --- | --- |
| `--require-verified` | Require descriptor and manifest to verify first |
| `--preview` | Show the resolved chain, targets, and conflicts without writing |
| `--map <ROOT=DEST>` | Remap an archived source root (repeatable) |
| `--json` | Emit the versioned restore result |

## OPTIONS

These apply to the classic surface (`xc [OPTIONS] PATH...`).

### Mode selection

| Flag | Meaning |
| --- | --- |
| `-c`, `--create` | Create an archive (default) |
| `-x`, `--extract` | Extract |
| `-l`, `--list` | List entries, no writes |
| `-t`, `--test` | Decode fully, verify, discard output |

These four are mutually exclusive.

### Format and codec

| Flag | Meaning |
| --- | --- |
| `--zstd`, `--gzip`, `--bzip2` (`--bz2`), `--xz`, `--tar`, `--7z`, `--zip` | Select a codec or container; mutually exclusive |
| `--format <FORMAT>` | Explicit format, chiefly for stdin where suffix inference is unavailable |

`--format` conflicts with the individual codec switches. Accepted values:

```
tar  tar.zst  tar.gz  tar.xz  tar.bz2  tar.lz4
zstd  gzip  bz2  lz4  xz  7z  zip
```

`tar.bz2` also accepts `tbz2` and `tbz`; `tar.lz4` accepts `tlz4`; `bz2`
accepts `bzip2`.

### Compression tuning

| Flag | Meaning |
| --- | --- |
| `--level <N>` | Compression level |
| `--threads <N>` | Worker threads; `0` (default) = one per logical core |
| `--long[=<N>]` | zstd long-distance matching; window log `27` when bare |
| `--ultra` | Unlock zstd levels 20–22 |
| `-e`, `--extreme` | XZ extreme mode (like `xz -e`) |
| `--fast[=<N>]` | zstd negative levels; `1` when bare |

`--long` and `--fast` require the `=` form to take a value.

Level ranges by codec, in the classic surface:

| Codec | Range | Default |
| --- | --- | --- |
| zstd | 1–19, or 1–22 with `--ultra` | 3 |
| gzip, bzip2 | 1–9 | 3 |
| xz | 0–9 | 3 |

A zstd level of `0` resolves to `3`. Levels 20–22 without `--ultra` are a usage
error rather than a silent clamp.

### Destination and conflicts

| Flag | Meaning |
| --- | --- |
| `-f`, `--force` | Overwrite an existing destination |
| `--keep-existing` | Keep existing extracted paths (the default) |
| `--overwrite` | Replace existing extracted files and links; never removes a non-empty directory |
| `--overwrite-if-newer` | Replace only when the archive member is newer |
| `--fail-on-conflict` | Stop extraction at the first existing-path conflict |
| `--in-place` | Write directly into the destination instead of staging first |

The four conflict policies are mutually exclusive. `--in-place` trades the
transactional staging and rollback guarantee for not needing temporary space.

### Metadata

| Flag | Meaning |
| --- | --- |
| `--preserve <GROUP>` | Restore a metadata group (repeatable, comma-separated) |
| `--no-preserve <GROUP>` | Do not restore a metadata group |
| `--strict-metadata` | Fail if extended metadata cannot be stored or restored |
| `--xattrs` | Store extended attributes and ACLs from the sources when packing |

Groups are `mode`, `times`, `ownership`, `xattrs`, `acls`, `security`, and
`all`. Defaults on extract:

| Group | Default |
| --- | --- |
| `mode` | on |
| `times` | on |
| `xattrs` | on |
| `acls` | on |
| `ownership` | **off** |
| `security` | **off** |

Ownership is deliberately opt-in and strict: requesting it asks the platform to
apply the archive's uid/gid, and any failure aborts extraction.

**Storing extended attributes is opt-in for `pack`, automatic for `backup`.**
Asking whether a file has extended attributes costs a syscall per file, and
most trees have none — on a 391,845-file corpus it found nothing every time. So
`xc pack` stores them only with `--xattrs`, matching GNU `tar`, while
`xc backup` always stores them, because a backup exists to be restored
faithfully. This covers POSIX ACLs too, which travel as extended attributes.

#### Comparing archive sizes against macOS `tar`

If you compare `xc` against `tar` on macOS and find `xc`'s archive
suspiciously smaller, the codec is almost certainly not the reason. Two
differences in *what gets archived* account for it, and neither is widely
known.

**macOS stamps `com.apple.provenance` on files, and Apple's `tar` stores it.**
Recent macOS attaches that extended attribute to files as they are downloaded
or copied — in practice, to nearly everything. Apple's `tar` (bsdtar) writes
extended attributes by default, as a pax `SCHILY.xattr.*` header attached to
every affected member. That costs roughly 1–2 KiB per file *regardless of the
file's own size*, so on a tree of many small files it can dominate the archive.

`xc` also stores extended attributes into tar by default, but it filters three
Apple attributes that describe this machine's copy of a file rather than the
file itself:

| Attribute | Why it is not archived |
| --- | --- |
| `com.apple.provenance` | Records where *this* copy came from; meaningless on another machine |
| `com.apple.decmpfs` | HFS+/APFS transparent-compression state, not file content |
| `com.apple.rootless` | System Integrity Protection label, not portable |

Portable attributes are kept. A file carrying `user.myattr` archives as
`SCHILY.xattr.user.myattr` exactly as it does under bsdtar; only the three
machine-local Apple attributes above are dropped.

**`xc` sorts entries; bsdtar uses directory order.** Sorted order places
similar files next to each other, so the compressor's window finds far more
cross-file matches. This is a genuine advantage, but it comes from the walk,
not the codec, and it shrinks to nothing on trees already stored in sorted
order or whose files are not similar to one another.

To compare like for like, take both differences out:

```bash
tar --format=ustar --no-xattrs -cf - -T <(find DIR | sort) | zstd -3 -T0 -o sys.tar.zst
```

```bash
xc pack DIR xc.tar.zst --level 3 --threads 0
```

Measured on a 10,316-file tree, the raw `tar` streams then match exactly
(21,456,896 bytes each), and the compressed results land within 0.3% of each
other. **At the same level, on the same bytes, zstd is zstd.** Left at their
defaults, the same tree gives bsdtar a 53 MiB stream against `xc`'s 21 MiB,
almost entirely extended-attribute pax headers.

If you need `com.apple.provenance` preserved — restoring onto the same machine,
or auditing where files came from — `xc` is not the tool for that archive; use
Apple's `tar`. Use `--strict-metadata` if you would rather a create fail than
silently drop metadata a format cannot hold.

### Member and source selection

| Flag | Meaning |
| --- | --- |
| `--exclude <GLOB>` | Exclude glob (repeatable) |
| `--exclude-from <FILE>` | File of exclude globs, one per line |
| `--include <GLOB>` | Include members matching a glob (list/test/extract) |
| `--member <NAME>` | Select an exact member (list/test/extract) |
| `--members-from <FILE>` | Read exact member names from a file |
| `--files-from <FILE>` | Read create sources from a file; `-` means stdin |
| `--verbatim-files-from` | Treat `--files-from` records as literal paths, leading dashes included |
| `--null` | Read `--members-from` / `--files-from` records as NUL-delimited |
| `-C`, `--directory <DIR>` | chdir before resolving sources |
| `--dereference` | Follow symlinks instead of storing them |
| `--links <MODE>` | Links the container cannot store: `fail` (default), `skip`, `dereference` |
| `--strip-components <N>` | Extract-side path stripping (default `0`) |

`--links` covers cases such as ZIP hard links and 7z links. The default refuses
to create an archive that would silently lose a link.

### Sources after create

| Flag | Meaning |
| --- | --- |
| `-k`, `--keep` | Keep sources (the default; present for muscle memory) |
| `--remove` | Delete sources after a successful create |
| `--allow-partial` | Commit an archive with unreadable or changed sources omitted |

`--remove` requires `--force` when stdout is not a TTY.

### Integrity and encryption

| Flag | Meaning |
| --- | --- |
| `--manifest` | Embed a versioned SHA-256 content and metadata manifest |
| `--manifest-signing-key <FILE>` | Sign the manifest with an unencrypted Minisign secret key |
| `--manifest-public-key <FILE>` | Minisign public key used to verify the signature |
| `--require-signature` | Require a valid embedded signature when testing or extracting |
| `--password-file <FILE>` | Read a password from a file; the final line ending is ignored |
| `--password-env <NAME>` | Read a password from an environment variable |
| `--password-fd <FD>` | Read a password from an inherited file descriptor |
| `--password-prompt` | Prompt without echoing |

The four password sources are mutually exclusive. `--manifest-public-key` and
`--require-signature` apply to test and extract only.

### Output and diagnostics

| Flag | Meaning |
| --- | --- |
| `-v`, `--verbose` | Per-entry logging; repeat for sizes |
| `--progress <MODE>` | `auto` (default), `bar`, `plain`, or `off` — see below |
| `--noprogress` | Alias for `--progress off` |
| `-q`, `--quiet` | Errors only, no progress bar |
| `--dry-run` | Print the plan (codec, level, threads, sources), write nothing |
| `--json` | Stable versioned JSON: a dry-run plan, or a test verification result |
| `--stats[=<MODE>]` | Wall, user, sys CPU time and CPU efficiency, on stderr |
| `--buf-size <BYTES>` | I/O buffer size, e.g. `64k`, `256k`, `1M`, `4M` |
| `--volume-size <BYTES>` | Split the completed archive into numbered parts, e.g. `700M`, `4G` |
| `-h`, `--help` / `-V`, `--version` | Help / version |

`--stats` requires the `=` form to take a value.

Volumes are written as `NAME.001`, `NAME.002`, … alongside the archive, with
the number widening past three digits if the part count needs it. The
base archive stays in place until every part is written and synced. Existing
numbered parts are rejected before a create begins, and missing or
non-contiguous parts fail before any archive parser runs.

### Progress

Packing shows a spinner immediately and promotes it to a percentage as soon as
it knows the total. It does not walk the tree before writing — that is what
lets the first member reach the archive straight away on a large tree — so the
total is counted on a background thread and the bar becomes determinate when
that lands. A tree still being counted keeps the spinner, which is honest:
`xc` genuinely does not know how far along it is yet.

The estimate is deliberately vague. It appears only after two seconds and 5%
of the work, and reads `about 40 s left` rather than `00:00:39`, which would
claim a precision an extrapolation does not have.

| `--progress` | Behaviour |
| --- | --- |
| `auto` *(default)* | A live bar on a terminal; one line per step when stderr is redirected |
| `bar` | The live bar, even into a pipe |
| `plain` | One line per 10% or 5 s, whichever is later — no redraws, no control characters. For CI logs and screen readers |
| `off` | Nothing. `--noprogress` is the same thing |

`plain` prints nothing at all for a job shorter than two seconds, so short
commands stay quiet. `-q` implies `off`, and suppresses warnings too;
`--noprogress` silences only the display.

Reading an archive — `unpack`, `check`, `info` — needs no such counting: the
total is the size of the file on disk, and the position is compressed bytes
consumed before the decoder. `list` shows no bar on a terminal, because the
names scrolling past are the progress, and `list --format json` never shows
one.

**The pack-side count is not free on a tree of many small files.** Packing
391,845 files costs about 5% more with progress on than with `--noprogress`,
because counting them is a second traversal of the tree. Reading the same
archive back costs about 1%, since nothing has to be counted. On trees of
fewer, larger files both are unmeasurable. Use `--noprogress` where it
matters.

## PROFILES

`--profile` on `xc pack` picks an outcome rather than a codec. Profiles are a
versioned contract: changing a default requires a new schema version.

| Profile | Goal | Default format |
| --- | --- | --- |
| `fast` | Finish sooner; accepts a larger result | `tar.zst` |
| `balanced` | Sensible general-purpose archive (default) | `tar.zst` |
| `small` | Use less storage; may take materially longer | `tar.zst` |
| `portable` | Read the archive on more systems; conservative metadata | `tar.gz` |

Resolved compression level:

| Profile | zstd | other codecs |
| --- | --- | --- |
| `fast` | 1 | 1 |
| `balanced` | 11 | 6 |
| `small` | 19 | 9 |
| `portable` | 3 | 6 |

An explicit `--level` always overrides the profile level, and `--explain`
reports which value won and why.

## ARCHIVE FORMATS

| Format | Create | Read |
| --- | --- | --- |
| `tar`, `tar.zst`, `tar.gz`, `tar.xz`, `tar.bz2` | yes | yes |
| `zstd`, `gzip`, `bz2`, `xz` (raw single file) | yes | yes |
| `7z`, `zip` | yes | yes |
| `tar.lz4`, `lz4` | **no** | yes |
| `rar`, `cbr` | **no** | yes (default-on `rar` feature) |
| `cbz`, `cb7` | yes | yes |
| `iso` | **no** | **no** — named, not read |

lz4 is a read-only compatibility format; asking to create one is an error that
names the alternatives.

**Comic-book archives are ordinary containers.** `.cbz` is ZIP, `.cb7` is 7z
and `.cbr` is RAR, so `xc` reads all three and writes the first two. Reading
works whatever the file is called, because the container is identified from its
magic bytes — a `.cbz` that is really a 7z still opens.

**ISO images are named but not read.** `xc` archives files; reading a
filesystem image is a different job, and the Rust ecosystem has no reader
mature enough to do it without mangling names. Rather than call a disc image
"unrecognized", `xc` says what it is and suggests `7z x` or mounting it.
Detection is by extension: an ISO's volume descriptor is 32 KB into the file,
far past what the format sniffer reads, and making every archive open probe
that far to improve one error message is not worth it.

**RAR is read-only, and permanently so.** `xc` lists, checks, inspects and
extracts RAR; it can never create one, because the compression algorithm is
proprietary and no implementation may legally exist. Asking for a `.rar`
destination is refused with that reason rather than a generic error.

Reading uses RARLAB's UnRAR, vendored through `unrar-ng`. Those C sources are
redistributable but **not** open source, so they sit behind a default-on `rar`
feature: `cargo install --no-default-features` builds an `xc` with none of that
code, which still recognizes a RAR and says it cannot read it. See
[THIRD-PARTY-LICENSES.md](THIRD-PARTY-LICENSES.md), which reproduces the clause
the UnRAR licence requires.

Members are written through `xc`'s own path handling rather than by UnRAR, so
a RAR gets the same staged commit and the same refusal of escaping paths as a
tar. One limitation is worth knowing: `xc check` verifies each member's CRC and
catches damaged headers, but a RAR **truncated** before a header boundary reads
as a clean end of archive — the library reports it that way — so it lists as
empty and passes. `unrar t` detects that case.

#### Multithreaded `tar.xz` costs compression, and the block size sets the price

`xz` parallelizes by cutting the stream into independent blocks. Each block
starts with an empty dictionary, so anything that would have matched across a
block boundary is compressed again from scratch. More blocks means more
threads can work at once and a larger archive.

How much larger depends entirely on how much long-range redundancy the input
has. On a 1.1 GiB corpus of model weights the penalty is +0.004% — invisible.
On 2.1 GiB of a congressional-record tree, where files repeat each other across
gigabytes, the default block size costs **+3.5%**:

| block size | archive vs single-threaded | wall (32 threads) |
| --- | ---:| ---:|
| 24 MiB (default at `-6`) | +3.54% | 21.3s |
| 48 MiB | +1.81% | 26.1s |
| 96 MiB | **+0.83%** | 32.6s |
| single-threaded | — | 194s |

`XC_XZ_BLOCK_SIZE` moves that trade. Raise it when the archive size matters
more than the wall clock, and remember an input only splits into
`size / block_size` blocks — beyond that, extra threads have nothing to do.

Memory is the other half. Each worker holds roughly five times the block size,
so `-9` (192 MiB blocks) wants about a gigabyte per thread; `--explain` prints
the estimate before the run rather than leaving the machine to find out.

Format is inferred from the destination suffix on create and from the suffix or
magic bytes on read. Magic-byte sniffing recognizes zstd, gzip, xz, bzip2, lz4,
7z, ZIP, and tar. Use `--format` when reading from stdin, where there is no
suffix to inspect.

## EXIT STATUS

| Code | Meaning |
| --- | --- |
| 0 | Success |
| 1 | Usage error — bad arguments, unknown flag, impossible combination |
| 2 | Extraction conflict — an existing path blocked a member. (A create destination that already exists is a usage error, 1.) |
| 3 | I/O error |
| 4 | Corrupt archive, or a member path that would escape the destination |
| 5 | Incomplete — the operation could not cover everything requested |
| 130 | Interrupted (SIGINT); the temporary destination is removed first |

## ENVIRONMENT

| Variable | Meaning |
| --- | --- |
| `XC_BUF_SIZE` | Default I/O buffer size. Accepts `64k`, `1M`, or a raw byte count. Minimum 4096; default 1 MiB. `--buf-size` overrides it. |
| `XC_XZ_BLOCK_SIZE` | Uncompressed bytes per `.xz` block when `--format tar.xz` runs with more than one thread. Accepts `64k`, `192M`, or a raw byte count. Defaults to three times the preset's dictionary — 24 MiB at `-6`, 192 MiB at `-9` — which is what `xz` itself uses. Smaller blocks buy parallelism and cost compression; larger blocks do the reverse. See the note below. |

## EXAMPLES

Pack a folder, letting `xc` name the archive and pick settings:

```bash
xc pack photos/
```

See what is inside, then validate it without writing anything:

```bash
xc list photos.tar.zst
xc check photos.tar.zst
```

Restore beside the archive (a lone top-level folder comes back as itself):

```bash
xc unpack photos.tar.zst
```

Restore one selected member:

```bash
xc -x --member photos/one.jpg photos.tar.zst ./restore
```

Stream over SSH, where neither side has a filename to infer from:

```bash
xc --format tar.zst photos - | ssh host 'xc -x --format tar.zst - /restore'
```

Maximum-ratio zstd with every core:

```bash
xc --zstd --level 19 --threads 0 folder file.tar.zst
```

Explain what a profile would do, without writing:

```bash
xc pack project/ --profile small --explain --dry-run
```

Compress a single file with no tar wrapper:

```bash
xc --zstd --level 19 bigfile.bin bigfile.bin.zst
```

Unpack without letting `xc` guess between packing and unpacking:

```bash
xc unpack backup.tar.zst          # isolated directory beside the archive
xc -x backup.tar.zst ./restore    # classic surface, explicit destination
```

Exclude build output, resolving sources relative to another directory:

```bash
xc --exclude '*.o' -C src folder ../backup.tar.zst
```

Split a large archive into DVD-sized parts:

```bash
xc --zstd --volume-size 4G library/ library.tar.zst
```

Embed and require a signed manifest:

```bash
xc --manifest --manifest-signing-key key.sec project/ project.tar.zst
xc -t --manifest-public-key key.pub --require-signature project.tar.zst
```

Delete sources only after the create succeeds:

```bash
xc --remove --force folder out.tar.zst
```

Sweep levels and codecs against a deterministic corpus:

```bash
xc bench --corpus mixed --codecs zstd,xz,gzip --levels 1..19:6 --format markdown
```

Take a labeled incremental backup and rehearse the restore:

```bash
xc backup --label nightly --incremental /backups/base /data /backups/2026-08-31
xc backup drill /backups/2026-08-31
```

## COMPATIBILITY AND RELEASE STATUS

`xc` is a new front end rather than a GNU tar drop-in, so the differences are
written down rather than discovered. The [tar migration
map](docs/tar-migration.md) gives the equivalent `xc` invocation for the common
`tar` recipes and marks each intentional difference, and the things `xc` does
not implement, as such.

The surface was checked against people rather than against itself: see the
[usability study](docs/usability-study.md) for the method and the
first-attempt success rates it reports.

**xc collects no usage data.** There is no telemetry, no phone-home, no
crash reporting and no analytics of any kind — nothing is sent anywhere. This
is a no-telemetry release gate, not a default: a build that collected anything
would not ship.

**Windows is supported**, and is built and tested on `windows-latest` (MSVC)
in CI alongside Linux and macOS. Four things behave differently there, by
design rather than by omission: sparse files are not detected, so a file with
holes is stored dense (its holes become zero bytes, and the archive is larger
but correct); extended attributes and ACLs are neither read nor written;
hard links are not folded, so a file with several names is archived once per
name instead of once with link headers; and the transactional staging that
makes a restore all-or-nothing is **best effort** rather than guaranteed —
Windows has no `openat`/`linkat` family, so xc checks each path component and
then acts on it, which holds against ordinary interference but not against
another process deliberately racing the same destination. Member names that
Windows cannot represent — reserved device names, a trailing dot or space, a
`:` alternate-data-stream name, reserved characters — are refused on Windows
rather than silently mangled; names that differ only by case are refused
before extraction on every platform, because a case-insensitive volume cannot
hold both. Ownership restoration (`--preserve ownership`) reports that it is
unavailable instead of pretending to succeed.

Version 0.1.0, and not yet published as binaries — `cargo install --path .` is
currently the only install route. Archive formats are stable; the CLI surface
is not yet frozen, though `--profile`'s defaults are a versioned contract
(`xc.profile.v1`) and changing one requires a new schema version.

## FILES

Generated reference output lives in `docs/generated/` and is produced by
`build.rs` from `docs/help-source.toml`:

| Path | Contents |
| --- | --- |
| `docs/generated/xc.1` | roff man page |
| `docs/generated/xc-help.md`, `xc-help.txt` | Job-oriented help |
| `docs/generated/xc.bash`, `xc.fish`, `_xc` | Shell completions |

`docs/examples.md` holds copyable examples; `xc help examples` prints the short
form. `docs/tar-migration.md` maps `tar` recipes onto `xc`, and
`docs/usability-study.md` records how the surface was tested. See also
`BENCHMARKS.md` for the benchmark methodology.

## SEE ALSO

`tar(1)`, `zstd(1)`, `xz(1)`, `gzip(1)`, `bzip2(1)`, `7z(1)`, `zip(1)`
