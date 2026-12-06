# Deleting members through a pipe

```sh
xct --delete -f backup.tar old/report.txt
xct --delete -f - old/report.txt < backup.tar > filtered.tar
gzip -dc backup.tar.gz | xct --delete -f - old/report.txt | gzip > filtered.tar.gz
```

`--delete -f -` reads an uncompressed tar stream from stdin and writes
the result to stdout. Use a different path for input and output when
redirecting files. Retained records are copied as stored, including GNU
long names, local PAX records, sparse maps, and member padding. File data
streams without buffering a whole member. The filter buffers metadata
for one member and a fixed number of I/O records.

This path follows GNU tar 1.35's delete behavior, including the treatment
of global PAX headers and occurrence selection. One surprising case is
that GNU tar can emit only complete records preceding the end marker
when nothing triggers a rewrite. For a small ordinary archive, the
result can be empty, even when no names were supplied. A missing name
still yields exit status 2. Use the named-file form when a no-op should
leave the archive intact.
[GNU tar delete reference](https://www.gnu.org/software/tar/manual/html_node/delete.html).

`xct` rejects compressed input and truncated members. On a pipe, bytes
already sent cannot be rolled back, so check the exit status before using
the result. The PAX sparse fixtures are checked with GNU tar's
independent listing and extraction paths because GNU tar 1.35's delete
filter can abort on those inputs.

Both the pipe and regular-file forms support checkpoints and
`--totals`. With a pipe, checkpoint dots go to stderr unless
`--index-file` redirects them. On a regular file, the rewrite becomes
visible only after the input is validated. A deletion that needs
no rewrite leaves an existing file in place. Use `-i` to continue
past internal end markers when deleting from concatenated archives.
See [record counts and verification](record-reporting.md).
