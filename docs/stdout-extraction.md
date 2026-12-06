# Extraction to standard output

`xct -xOf archive.tar path/in/archive` writes that member's contents
without creating it on disk. You can name several members. Their payloads
are written in archive order, with no delimiter. Verbose listings go to
stderr or the configured report file. Diagnostics stay on stderr.
Directories, links, devices, and FIFOs do not produce payload bytes.

Selection uses stored names. If you also pass `--strip-components=N`,
members with too few components are counted as found but skipped. The
option changes the effective name used by extraction and reporting, not
the name to pass on the command line. See [name transforms and stripping](name-transformations.md).

On a pipe or socket, sparse holes are emitted as zeros. When stdout is
redirected to a regular file, each sparse member seeks from the start of
that file, as GNU tar does. A later sparse member can overlap earlier
output. Use a pipe if you need a concatenated stream of several members.

A failed payload write normally produces a diagnostic and status 2.
A closed pipe ends the command with SIGPIPE. `-O` takes precedence over
`--to-command`. When both are supplied, GNU tar suppresses the ordinary
file write error and does not start a command.

[GNU tar's stdout extraction reference](https://www.gnu.org/software/tar/manual/html_node/Writing-to-Standard-Output.html)
