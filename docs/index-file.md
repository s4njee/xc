# Report files in `xct`

```sh
xct -tRf backup.tar --index-file=members.txt
xct -cvzf - --index-file=members.txt project > backup.tar.gz
xct -xvOf backup.tar --index-file=extract.log project/report.txt > report.txt
```

`--index-file=FILE` redirects member listings, block positions, label
reports, differences from `--compare`, `--verify` listings, and checkpoint
dots. Archive bytes, data from `-O`, and output from user commands keep
their own destinations. Warnings, errors, checkpoint echoes, and totals
still go to stderr. The report is text output, not a binary lookup index.

The report is opened relative to the original working directory and
overwrites a previous report. It can be empty if the operation has
nothing to report. `--index-file=-` names a literal file called `-`.
[GNU tar verbose output](https://www.gnu.org/software/tar/manual/tar.html).

`xct` rejects conflicts with named archives, explicitly specified
source files, named file lists, and other output streams before truncating an
existing report. A report under a source tree is not included in its
own archive. Use a separate path from files being restored. Unlike GNU
tar 1.35, `xct` reports failures to write the index, such as running out
of space.
