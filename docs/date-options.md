# Dates and cutoffs in `xct`

```sh
xct -cf release.tar --format=pax --mtime='2025-01-01 12:00:00 UTC' --clamp-mtime project
xct -cf changed.tar --newer-mtime=./last-backup project
xct -tf changed.tar -N '2025-01-01 UTC' --show-omitted-dirs
```

`--mtime` sets the stored modification time. With `--clamp-mtime`, it
only replaces modification times that are later than the supplied time.
Use PAX format to store fractional seconds.

`-N` (`--newer` or `--after-date`) accepts files at or after the cutoff
by either modification time (mtime) or inode status-change time (ctime)
when writing. `--newer-mtime` tests only mtime. Directories are still
traversed so that a newer child can be found in an older directory.
Append and update apply the cutoff to input files, not existing records.
These options do not date-filter `--delete` or `--concatenate`.

When listing, comparing, or extracting, both options use the stored tar
header's mtime in whole seconds. GNU tar 1.35 also uses that whole-second
value for the selected entry, even when a PAX record supplies a different
or fractional timestamp. Without a cutoff, the effective PAX time is used.
`--show-omitted-dirs` reports skipped archive directories to stderr.

Dates can be Unix timestamps such as `@1735732800.5`, path references such
as `./last-backup` or `/tmp/last-backup`, or text such as an ISO date,
`yesterday`, or `2025-01-01 12:00:00 UTC 2 days ago`. Reference paths
are resolved from the original working directory, unaffected by `-C`.
Pass `./name` for a relative path. Text is parsed in Rust using the
[uutils date parser](https://github.com/uutils/parse_datetime). Exact
compatibility with every GNU date expression and timezone edge case is
not claimed.

`--pax-option` can use these dates inside braces. Prefer a date without
commas because commas delimit separate PAX assignments.

```sh
xct -cf release.tar --pax-option='mtime:={2025-01-01T12:00:00Z}' project
```
