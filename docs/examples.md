# Job-first examples

This page is the source material for the first-use path. The commands below use
the CLI that exists today and are copyable as written. Run the smoke check with
`sh docs/examples.sh`; it creates a temporary fixture and exercises the five
core jobs without modifying the checkout.

## Five core jobs

### 1. Pack a folder

```bash
xc pack project/
xc pack project/ project.tar.zst
```

`pack` derives `project.tar.zst`, selects the balanced zstd level-11 profile,
and refuses to overwrite a derived destination. Put an archive-suffixed
destination after the sources when you want a specific name; use `--output PATH`
only for a destination without a recognized archive suffix. Use `--profile
portable` for tar+gzip, or `--explain` to show the resolved format, level,
threads, and metadata policy. Add `--dry-run` first when you want to inspect the
resolved plan.

### 2. See what is inside

```bash
xc list project.tar.zst
xc list --format long project.tar.zst
xc info --json project.tar.zst
```

`list` prints members; `info` reports validated archive totals and metadata.
Neither command extracts files.

### 3. Check an archive

```bash
xc check project.tar.zst
xc check project.tar.zst --json
```

The test mode fully decodes the archive and discards output. JSON is the stable
`xc.manifest.verify.v1` result for scripts.

### 4. Restore safely

```bash
xc unpack project.tar.zst
```

`unpack` derives an isolated sibling directory from the archive name. Extraction
validates the complete archive before materializing selected output, stages the
destination, and keeps existing conflicting paths by default. Use `--here` only
for an explicit current-directory restore; `--overwrite`,
`--overwrite-if-newer`, `--fail-on-conflict`, `--in-place`, `--preserve`, and
`--strip-components` work on `unpack` directly.

### 5. Restore one file

```bash
xc -x --member project/config.yml project.tar.zst ./restore
xc -l --include 'project/*.toml' project.tar.zst
```

Selection is applied after the archive's complete validation pass. `--member`
matches an exact normalized member name; `--include` accepts a glob. A missing
exact member is an error, and an excluded exact member is reported as excluded.

## Send an archive over SSH

```bash
xc --format tar.zst project - | ssh host 'xc -x --format tar.zst - /restore'
```

The local command writes archive bytes to stdout and diagnostics to stderr. ZIP
and 7z require seekable output and cannot use this stream form. This example
requires `xc` on the remote host and an SSH account that can write `/restore`.

## Profiles

`pack` resolves the stable `fast`, `balanced`, `small`, and `portable` profiles.
Use an explicit output suffix or `--format` to constrain the container; use
`--level` and `--threads` when an expert setting must override the profile.
`--explain` prints the versioned resolution instead of asking users to infer it
from codec flags:

| Profile | Intended choice | Current integration status |
|---|---|---|
| `fast` | Minimize elapsed time and memory use. | `xc pack project --profile fast` |
| `balanced` | Default trade-off for ordinary archives. | `xc pack project` |
| `small` | Favor archive size over time and memory. | `xc pack project --profile small` |
| `portable` | Favor broadly available tar-family compatibility. | `xc pack project --profile portable` |

Profiles are versioned and deterministic. The output suffix constrains the
format, and explicit level/thread flags win over profile defaults.
