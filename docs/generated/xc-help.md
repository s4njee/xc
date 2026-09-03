# xc — safe archive jobs

Pack, inspect, check, and safely unpack archives without choosing a codec first.

## Five core jobs

### 1. Pack a folder

```bash
xc pack project/ project.tar.zst
```

Create an archive at the positional destination with the balanced profile.

### 2. See what is inside

```bash
xc list project.tar.zst
```

List validated archive members without extracting files.

### 3. Check an archive

```bash
xc check project.tar.zst
```

Decode and validate the complete archive while discarding output.

### 4. Restore safely

```bash
xc unpack project.tar.zst
```

Restore the single top-level folder as itself, else into an isolated sibling directory, with staging and keep-existing conflicts. Add --only PATH to restore selected members.

### 5. Restore one file

```bash
xc -x --member project/config.yml project.tar.zst ./restore
```

Restore one exact member after the complete archive has been validated. The job-surface spelling is xc unpack project.tar.zst --only project/config.yml.

## More commands

### Read one file

```bash
xc cat project.tar.zst project/config.yml
```

Print one file member to stdout; diagnostics stay on stderr.

## Safe defaults

unpack restores a lone top-level folder as itself, else beside the archive into an isolated directory; existing paths are kept; extraction stages and commits transactionally; create fails closed if a requested source cannot be read or changes during the walk.

## Send over SSH

```bash
xc --format tar.zst project - | ssh host 'xc -x --format tar.zst - /restore'
```

## Advanced controls

Codec switches, compression levels, thread counts, metadata policy, and compatibility formats remain available when a job has a specific interoperability requirement.

| Option | Description |
|---|---|
| `--profile fast|balanced|small|portable` | Choose the outcome-oriented compression profile; balanced is the default. |
| `--output PATH` | Choose a destination without an archive suffix; derived destinations are not overwritten. |
| `--here` | Opt into restoring into the current directory instead of an isolated sibling. |
| `--overwrite --overwrite-if-newer --fail-on-conflict --keep-existing` | Choose the extraction conflict policy on xc unpack; keep-existing is the default and never removes a non-empty directory. |
| `--strip-components N` | Strip N leading path components when restoring with xc unpack; refused alongside the smart single-top-folder destination. |
| `--preserve GROUP --no-preserve GROUP --strict-metadata` | Restore (or skip) metadata groups on xc unpack: mode, times, ownership, xattrs, acls, security, or all; --strict-metadata fails when a group cannot be restored. |
| `--only PATH` | Restore only the named members on xc unpack: exact names, or include globs when the value contains *?[{. |
| `-C DIR` | Chdir before resolving pack sources on xc pack; a relative destination resolves inside DIR, as on the classic surface. |
| `--exclude-from FILE` | Read pack exclude globs from a file, one per line. |
| `--files-from FILE --null --verbatim-files-from` | Read pack sources from a file (repeatable, - for stdin); --null reads NUL-delimited records, --verbatim-files-from keeps leading dashes literal. |
| `--remove` | Delete pack sources after a successful create; requires --force off a TTY, and never removes . or ... |
| `--stats` | Show wall, user, and sys CPU time on stderr after a pack. |
| `--include-junk` | Keep OS junk (.DS_Store, ._* sidecars, __MACOSX/, Thumbs.db, desktop.ini, .Spotlight-V100, .Trashes) when packing; excluded by default, never filtered by backup. |
| `--no-junk` | Drop OS junk members when restoring instead of keeping them; the count is reported as skipped. |
| `--in-place` | Skip staging and rollback protection when temporary space is unavailable. |
| `--zstd --gzip --xz --bzip2 --7z --zip --tar` | Select a compatibility format explicitly when the job requires it. |
| `--level N --threads N` | Override profile compression level or codec workers; -T0 means one worker per logical core. Reading and framing sources is single-threaded, so -T scales the codec, not the whole pack. |
| `--dry-run` | Validate the operation and print the resolved plan without writing. |
| `--xattrs` | Store extended attributes and ACLs from the sources. Off by default for pack, since probing costs a syscall per file and most trees carry none; xc backup always stores them so a restore is faithful. |
| `--progress auto|bar|plain|off` | How progress is shown. auto draws a bar on a terminal and prints one line per step elsewhere; bar forces the bar; plain is the line-per-step form for CI logs and screen readers; off shows nothing. --noprogress is off by another name. |
| `--quiet` | Suppress progress and warnings while retaining errors. |
