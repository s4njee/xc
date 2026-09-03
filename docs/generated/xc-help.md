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

Restore into an isolated sibling directory with staging and keep-existing conflicts.

### 5. Restore one file

```bash
xc -x --member project/config.yml project.tar.zst ./restore
```

Restore one exact member after the complete archive has been validated.

## Safe defaults

unpack restores beside the archive into an isolated directory; existing paths are kept; extraction stages and commits transactionally; create fails closed if a requested source cannot be read or changes during the walk.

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
| `--overwrite` | Replace eligible extracted files and links; never removes a non-empty directory. |
| `--in-place` | Skip staging and rollback protection when temporary space is unavailable. |
| `--zstd --gzip --xz --bzip2 --7z --zip --tar` | Select a compatibility format explicitly when the job requires it. |
| `--level N --threads N` | Override profile compression level or codec workers; -T0 means one worker per logical core. Reading and framing sources is single-threaded, so -T scales the codec, not the whole pack. |
| `--dry-run` | Validate the operation and print the resolved plan without writing. |
| `--xattrs` | Store extended attributes and ACLs from the sources. Off by default for pack, since probing costs a syscall per file and most trees carry none; xc backup always stores them so a restore is faithful. |
| `--progress auto|bar|plain|off` | How progress is shown. auto draws a bar on a terminal and prints one line per step elsewhere; bar forces the bar; plain is the line-per-step form for CI logs and screen readers; off shows nothing. --noprogress is off by another name. |
| `--quiet` | Suppress progress and warnings while retaining errors. |
