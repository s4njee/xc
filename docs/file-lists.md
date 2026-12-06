# GNU tar file lists

`-T FILE` or `--files-from=FILE` reads one filename per line. Spaces,
tabs, and carriage returns in names are significant, including at
either end of a name. Normal lists decode GNU backslash escapes and
interpret a line beginning with a dash as a file-selection directive.
For example, use `--add-file=-draft` for a name starting with a dash,
or put `-C photos` on one line to change the directory for names that
follow. A directive and its argument belong on the same line.

Use `--null` before `-T` to read names separated by NUL bytes and turn
off escape and directive handling. `--no-verbatim-files-from` turns
that handling back on without changing the separator. `--no-null`
resets both settings to their normal newline-list defaults. Without
`--null`, an unexpected NUL switches that list to NUL separators
from that point onward and warns unless `filename-with-nuls` is disabled.
It does not change escape or directive handling.

Options that control the separator or verbatim interpretation take
effect when the next list opens. A directive inside a list can change a
nested list's interpretation without changing the current list. Name
unquoting and directory selection can change between individual names.
An unrecognized directive reports its file and line number, continues
with the following lines, and sets a failure exit status.

Both the ordinary and [ordered](same-order.md) readers use the same
record handling. Ordered reads can start processing the archive before
the file list ends. Ordinary runs still gather names up front. In
particular, their output archive may not yet exist when a fatal list
error is detected, whereas GNU tar can already have opened it for writing.

[GNU tar file-list reference](https://www.gnu.org/software/tar/manual/tar.html#files)
