# Ordered member selection in `xct`

`-s`, `--same-order`, and `--preserve-order` make list, extract, and
compare consume requested names in the order members occur in the archive.
They do not sort the archive or its operands.

For example, if `backup.tar` contains `photos` before `notes`, use
`xct -stf backup.tar photos notes`. Asking for `notes photos` instead
skips the earlier `photos` and reports it missing unless it appears again
after `notes`. The current operand stays active while it matches, so
successive copies of a member and recursive directory contents can belong
to the same operand.

Names supplied by `-T` are normally pulled one at a time. This works for
stdin, nested lists, and NUL-delimited filenames. Positional `-C` and
matching options apply as the names are read. For example, extract the two
groups into separate, existing directories with
`xct -sxf backup.tar -C /tmp/one photos -C /tmp/two notes`.
See [file-list syntax](file-lists.md) for separators, directives, and
verbatim names.

With `--index-file`, `xct` loads the name lists before opening the report.
This protects inputs when they share an inode with the report, including
lists referenced from other lists. Ordered matching still applies, but the
bounded-memory list reader is not used in that combination.

The GNU tar fixture covers the three spellings, missing and repeated names,
recursive and wildcard matches, occurrence limits, nested and NUL-delimited
lists, and per-operand destinations. A separate pipe fixture keeps the
filename input open until it sees the first archive member on stdout.
