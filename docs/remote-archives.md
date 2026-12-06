# Remote archives in `xct`

`xct` can create, list, extract, compare, and check the label of an
archive named `[USER@]HOST:PATH`. The host must have a GNU
`rmt` server or a compatible tape server. `xct` runs the transport and
speaks the RMT protocol itself. It does not run `tar` on either host.

```sh
xct -czf backup@fileserver:archives/project.tar.gz project
xct -cf backup@fileserver:archives/filtered.tar.gz -I 'gzip -1 -n' project
xct -tf backup@fileserver:archives/project.tar.gz
xct -xf backup@fileserver:archives/project.tar.gz -C restored
xct -cWf backup@fileserver:archives/verified.tar project
xct --rmt-command=/usr/sbin/rmt-tar -tf backup@fileserver:archives/project.tar.gz
xct --force-local -tf 'project:2026.tar'
```

The default transport is `ssh` from `PATH`. The default server command
is `/usr/libexec/rmt`; override it with `--rmt-command` if the server is
installed elsewhere. `--rsh-command` takes a program name or executable
path, not local shell syntax. It receives `HOST`, optional `-l USER`,
and the server command, in that order. The remote archive path travels
in the protocol rather than as part of the shell command. Paths with a
slash before the first colon are local, as are all paths with
`--force-local`.

Plain tar, the built-in filters, and external filters selected with
`-I` stream over the connection. External programs run locally and
receive `-d` when reading. The legacy switches `-Z`, `--lzip`,
`--lzma`, and `--lzop` also work over RMT. Install the corresponding
programs on the client. Remote LZMA reads can use the built-in decoder.

Compressed writes fill RMT records without staging a whole archive.
Zstandard uses a valid skippable frame for the padding. LZMA-alone uses a
short last record because its external decoder can reject zero padding.
On read, `xct` also handles GNU tar's padded LZMA-alone records without
discarding any bytes inside the compressed member. A custom `-I`
decoder should accept trailing record padding.

Uncompressed reads are sequential by default. `-n` enables record
skipping if the server supports seeking and can report the archive
length.

Uncompressed GNU and PAX [multi-volume archives](multi-volume.md) can
rotate between remote and local files. Use `-L` to set a fixed volume size
when writing. Provide names with repeated `-f`, the volume prompt, or
the `-F` script. On remote reads, a nonfatal `ENOSPC` signals the
end of the medium. On writes, `xct` also rotates on recoverable
`ENOSPC`, `EIO`, `ENXIO`, or a block-aligned short count. It waits
for a close acknowledgment before replaying the unwritten blocks on the
next volume. GNU tar 1.35 can close its pipe prematurely on a positive
short count and report a close error even when the resulting volumes are
readable. `xct` keeps the session open for a normal close.
Append, update, and concatenate also work on seekable remote volume
sets. `xct` opens the volumes for reading and writing and seeks back
on the final connection before rewriting the end record. It does not
reopen the volume between those phases.

Use `-W` on a single uncompressed archive to compare its contents to the
sources immediately after writing. `xct` rewinds and
reads through the same RMT session. If the server refuses to rewind,
`xct` reports that verification was skipped with the GNU tar warning
and does not remove sources or advance an incremental snapshot. A
payload difference returns status 1. A truncated read-back or a failed
close returns status 2.

On a seekable remote file, `-r` appends, `-u` appends only new or newer
members, `-A` concatenates local archive files, and `--delete` removes
selected members. Append and update seek past existing payloads. Delete
moves retained records earlier in the same file and writes new end
markers. These are in-place edits rather than atomic replacements. Use
separate files for the destination and the concatenation inputs.

Like GNU tar, RMT concatenation copies each local archive operand including
its end markers. Use `-i` to read past an earlier operand's end markers
when listing or extracting concatenated archives. A remote delete
does not truncate the file. Use ordinary reads after deletion, since `-i`
can expose the old bytes beyond the new end markers. Verification of a
remote delete reads from the beginning, so its reports can differ from
GNU tar 1.35's reports when rewinding after deletion. The delete command
validates headers and end markers before the first in-place write.
Checkpoint actions and counts apply to the subsequent compaction and
verification, not the preliminary validation reads.

Use a new destination for each archive. The GNU RMT create mode opens
without truncation, so writing a shorter archive over a longer remote
file can leave old bytes after the new data. Local archive backup policies
do not rename remote destinations. Remote mutation requires a seekable
uncompressed archive. Mutation across volumes remains unsupported.
For a device attached directly to this system, see
[Linux tape support](linux-tape.md).

The interoperability fixture uses GNU tar and the installed GNU RMT server
through a local transport stub. It tests both directions, all built-in
and legacy filters, label checks, compare, explicit seeks, paths
containing spaces, both scripted and named volume rotation, and
verification on the same connection used for writing. A gated filter
fixture checks that writes start before the input ends and that a
label-only read can cancel a pending RMT read. Other fixtures cover
archive mutations, malformed replies, truncated payloads, incomplete
writes, bad read-back data, and close errors. They do not connect to an
SSH server or require credentials.

[GNU tar media reference](https://www.gnu.org/software/tar/manual/html_chapter/Media.html)
