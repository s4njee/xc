# xc and xct

**`xc`** is a Rust multi-format archiver with separate current-file and total compression progress. **`xct`** is a Rust implementation of GNU tar's command-line interface. It is currently a compatibility preview, not a drop-in replacement for all GNU tar invocations.

## Install or build

See the [installation guide](docs/install.md) for the x86-64 GNU/Linux
bundle, checksum verification, man pages, and runtime dependencies.
The [format matrix](docs/formats.md) distinguishes built-in formats,
optional helpers, and stream support.

To build on Linux, install Rust, a C toolchain, pkg-config, and libarchive development headers. On Debian or Ubuntu, the native packages are `build-essential pkg-config libarchive-dev`.

```sh
cargo build --release --locked
cargo install --path . --locked
```

For ZIP, 7z, and RAR, `xc` needs libarchive and an installed UTF-8 locale. To **create** RAR files, install the separate RARLAB `rar` executable on your PATH. Listing and extraction do not need it. Neither binary runs GNU tar at runtime. See the [container backend notes](docs/container-backends.md) for supported variants, temporary storage, and interoperability tests.

## xc

```sh
xc create backup.tar.zst project/
xc create backup.7z project/
xc list backup.7z
xc extract backup.7z -C restored
xc compress trace.log trace.log.xz
xc decompress trace.log.xz trace-copy.log
xc create - --format tar.gz project/ | xc list -
```

- Create, list, and extract plain tar, gzip/bzip2/xz/zstd-compressed tar, ZIP (including ZIP64), and 7z. ZIP and 7z use libarchive. 7z creation uses solid LZMA2 by default and can read both solid and non-solid archives.
- Read legacy RAR and RAR5 with libarchive. RAR creation stages regular files and directories in temporary storage, delegates compression to RARLAB, and verifies the result before publishing. RAR creation currently rejects symlinks. It reports phases and the final ratio, since the external encoder does not expose reliable per-file byte counters.
- `compress` and `decompress` are for individual gzip, bzip2, xz, and zstd streams. Use tar to combine multiple inputs. A filename suffix or `--format` selects the writer. Reads detect the format from the contents.
- Tar and raw streams support `-` for stdin or stdout. ZIP, 7z, and RAR require a named file on read. Archives written to a named file are published only on success. `xc` does not replace existing files unless you pass `--overwrite`.
- An explicit `--format` takes precedence over the output suffix. `--level` accepts 0–9 for gzip, xz, ZIP, and 7z, 1–9 for bzip2, 0–22 for zstd, and 0–5 for RAR. Plain tar has no compression level. ZIP level 0 stores entries without compression.
- `--progress=auto` shows the current file and overall progress on stderr in a terminal. Use `always` for plain-text updates when stderr is redirected, or `never` to suppress progress. Rate is uncompressed payload processed in MiB/s. Ratio is archive bytes divided by input payload bytes. A leading `~` means provisional, and `—` means not yet measurable. Reading 100% of the input is not completion. The final summary follows archive finalization and successful output.
- On a sparse-capable filesystem, extracting a GNU or PAX sparse tar preserves holes instead of writing them as allocated zeros. Tar metadata extension records are limited to 16 MiB per record.
- Encrypted, split, and self-extracting archives are outside the current scope. Archive formats differ in their support for links, permissions, and extended metadata.

### Experimental bzip3

Build with `cargo build --release --locked --features experimental-bzip3`
and shared libbzip3 1.5.5 or newer to enable raw `.bz3` streams and
`.tar.bz3` archives. The codec is off in default builds.

```sh
xc compress trace.log trace.log.bz3 --level=8
xc decompress trace.log.bz3 trace-copy.log
xc create - --format tar.bz3 project/ | xc list -
```

For bzip3, `--level` is the block size in MiB (1–32, default 16).
Reads detect the upstream `BZ3v1` file stream by its contents and reject
block sizes over 32 MiB. See the [optional build requirements](docs/install.md#experimental-bzip3).

## xct compatibility preview

```sh
xct cvf backup.tar project/
xct -tvf backup.tar
xct --extract --file=backup.tar -C existing-directory project/README
xct -xf backup.tar --one-top-level=restored --backup=numbered
xct -rf backup.tar added.txt
xct --delete -f backup.tar added.txt
xct -cf backup.tar.gz -I 'gzip -9' project/
xct -cf clean.tar --sort=name --exclude-vcs --exclude-caches-all project/
xct -tf backup.tar.gz --checkpoint=1 --totals
xct -c -g project.snar -f full.tar project/
xct -c -g project.snar -f delta.tar project/
```

| Area | Current support |
| --- | --- |
| Invocation | GNU old-style, clustered short options, long options and supported unambiguous prefixes |
| Operations | Create, list, extract, compare, append, update, concatenate, delete, and verify for ordinary archives |
| Selection | Positional `-C` and matching flags, file lists, `--null`, VCS and cache exclusions, `--strip-components`, `--occurrence`, and `--starting-file`. See [selection and traversal](docs/member-selection.md). |
| Interactive selection | `-w` asks before adding or extracting entries. Prompts stay separate from binary streams. See [confirmation behavior](docs/interactive.md), including the GNU tar 1.35 behavior of `--delete`. |
| Dates and cutoffs | Set archive times with `--mtime`, limit them with `--clamp-mtime`, or select newer files with `-N` and `--newer-mtime`. Dates can be textual, Unix timestamps, or taken from a reference file. See [date options](docs/date-options.md). |
| Removing sources | `--remove-files` removes successfully archived inputs after create, append, or update finishes. Excluded files and unchanged update inputs stay on disk. See [source removal](docs/remove-files.md). |
| Restore policies | Keep, skip, or back up existing files, control directory metadata restoration, and extract into a dedicated top-level directory. See [restore policies](docs/restore-policies.md). |
| Name transformations | Rename members or link targets on write or read with `--transform`. Preview effective names with `--show-transformed-names`. See [syntax and examples](docs/name-transformations.md). |
| Traversal | `--sort=none\|name\|inode`, `--one-file-system`, `--dereference`, `--hard-dereference`, and `--check-links` |
| Compression | `-z`, `-j`, `-J`, `--zstd`, `-a` and compression detection on named reads. `-I` streams through an external command. The legacy `-Z`, `--lzip`, `--lzma`, and `--lzop` switches need suitable helpers on `PATH`. |
| Hooks and reporting | `--to-command` streams regular members to a shell command. `--checkpoint`, `--checkpoint-action`, and `--totals` report archive records, including volume changes, label checks, and single-volume mutation. [Record reporting](docs/record-reporting.md). |
| Block positions and seeking | `-R` reports member positions and end markers. Regular uncompressed archives can skip unwanted payload unless you use `--no-seek`. See [record reporting](docs/record-reporting.md). |
| Report files | `--index-file=FILE` redirects member listings, block markers, and other archive reports. Standard output can still carry the archive or extracted bytes. See [report files](docs/index-file.md). |
| Warnings | Use `--warning=KEYWORD`, `--warning=no-KEYWORD`, or `--warning=none` to control [mapped diagnostics](docs/warning-controls.md) without changing the exit status. |
| Tar records | GNU, ustar, v7 and POSIX/PAX output for ordinary files, directories and links. Record padding and blocking-factor controls. `--sparse` supports old GNU and PAX 0.0, 0.1 and 1.0 layouts, including named volumes. |
| Linux metadata | `--xattrs` and `--acls` use PAX for regular files and directories. Xattrs restore only the `user.*` namespace by default, with explicit include and exclude patterns. `--selinux` preserves [SELinux file contexts](docs/selinux.md), including on symlinks. Ownership restoration depends on privileges. PAX can preserve subsecond timestamps. `--mode` accepts symbolic and octal values. See [ownership maps and permission overrides](docs/metadata-overrides.md). |
| Mutation | Named, seekable, uncompressed files, including local files and remote RMT files. `--delete -f -` also rewrites a single archive through pipes. See [delete-as-filter behavior](docs/delete-filter.md) and [remote mutation limits](docs/remote-archives.md). |
| PAX keyword controls | Use `--pax-option` to set global defaults, override per-file fields, delete keywords, or name extended headers. See [PAX options](docs/pax-options.md). |
| Incremental backups | `-g` reads GNU snapshot versions 0–2 and writes version 2. `--level=0` starts a new series. GNU and PAX dump directories support restoring deletions and directory moves with `-G`. |
| Multiple volumes | Create, list, extract, compare, append, update, and concatenate uncompressed GNU/PAX volumes using local files, seekable RMT files, or Linux tape. `-L` sets the volume size, repeated `-f` names the parts, and `-F` or an interactive prompt can supply more paths. See [multi-volume examples](docs/multi-volume.md). |
| Archive labels | Write or require a label with `-V`, or inspect the first label without reading payloads with `--test-label`. See [label examples](docs/archive-labels.md). |
| Environment | `TAPE` and `TAR_OPTIONS` for supported options |
| Remote archives | Create, list, extract, compare, and check labels on single-volume GNU RMT archives with built-in or external filters. See [remote configuration](docs/remote-archives.md). |
| Linux tape | Named Linux tape devices support physical-record I/O, mutation, and single-volume same-descriptor verification. Deletion is limited to one volume. [Usage and limits](docs/linux-tape.md). |
| Remaining parity | Complex incremental and multi-volume combinations, physical tape over RMT, some PAX block positions during multi-volume creation, GNU's full date grammar, and exact behavior for many GNU options and diagnostics. |

To restore an incremental series, run `xct -xGf` for the full backup and then for each delta in order, against the same initially empty destination. For multi-volume backups, use `-M` and supply each backup's volume paths in order with repeated `-f`. No snapshot file is needed for restore. Incremental extraction can delete files not present at backup time under archived directories.

Extraction is confined to the selected destination by default. Some path and link behavior intentionally differs from GNU tar in this preview. For existing scripts, check the supported flags in `xct --help` and validate the workflow against GNU tar 1.35 before swapping binaries.

See the [GNU tar compatibility inventory](docs/xct-compatibility.md) for per-option status, mode restrictions, and test evidence.

## Test

```sh
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets -- --nocapture
```

The [interoperability matrix](docs/interoperability.md) documents reference tools, format and action coverage, and optional checks. GNU tar is a test oracle only. The full project roadmap remains in [plan.md](plan.md).
