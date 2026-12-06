# Named multi-volume archives

`xct` creates, lists, extracts, compares, appends to, and updates uncompressed
GNU and POSIX/PAX multi-volume archives. It can also concatenate ordinary
tar archives onto the end of a volume set. Supported media are local files,
[Linux tape devices](linux-tape.md), and seekable
[remote RMT files](remote-archives.md).
It streams member data across the parts without assembling a complete
archive on disk.

```sh
xct -c -L 65536 -f backup.01 -f backup.02 -f backup.03 project/
xct -tM -f backup.01 -f backup.02 -f backup.03
mkdir restored
xct -xM -f backup.01 -f backup.02 -f backup.03 -C restored
xct -rM -L 65536 -f backup.01 -f backup.02 -f backup.03 -f backup.04 notes.txt
```

Supply the parts in their original order. `-L` implies `-M` and takes a
size in KiB unless you use a suffix. A part rolls over at a record
boundary, so its size can be rounded up to a multiple of
`--blocking-factor` times 512 bytes. A nonzero limit below one record is
an error. Use the default GNU format for smaller volume sizes. POSIX
continuation records need room for both their extended header and member
header.

Once the list runs out, `xct` prompts for each remaining volume. Enter
`n PATH` to provide a different path, `?` to see the choices, or `q` to
abort. If the next path can't be opened, the prompt repeats at the same
volume number. Enter `!` to open a subshell using `$SHELL` (or `/bin/sh`
when unset). `--restrict` removes this choice and rejects `!`.
With `-w`, a member confirmation can be followed immediately by a
volume prompt if the selected member runs across volumes. See
[interactive input and output](interactive.md).

Use `-F` (`--info-script`, also spelled `--new-volume-script`) to choose a
volume programmatically. `--restrict` does not disable an explicitly
configured script. The script is given
`TAR_ARCHIVE`, `TAR_VOLUME`, `TAR_BLOCKING_FACTOR`, `TAR_SUBCOMMAND`,
`TAR_FORMAT`, `TAR_VERSION`, and `TAR_FD`. Write the next pathname
followed by a newline to that descriptor. `TAR_VOLUME` is the number of
the *upcoming* part. With `--volno-file`, the file stores the last volume
number in use and can seed a subsequent invocation.

Configured paths, prompt replies, and script results can mix local and
remote files. A remote volume is closed and acknowledged before the next
one is opened. For example, use `-f fileserver:/backups/part.01 -f part.02`
with the same `--rsh-command` and `--rmt-command` that you use for a
single remote archive.

On restore, a member spanning more than one part is checked against the
continuation name, remaining byte count, and offset. GNU-format
continuations can store only the first 100 bytes of a long name. PAX
continuations carry the full name. These checks detect reordered volumes
when they interrupt a member. A part starting at an ordinary member
header does not necessarily contain any sequence information.

On a remote read, a nonfatal `ENOSPC` response marks the end of a volume.
On write, `xct` also switches volumes after a block-aligned short write
or a recoverable `ENOSPC`, `EIO`, or `ENXIO`. It retries only the
unwritten blocks and computes the next continuation header from the
first of those blocks. A failed remote close or a write that ends inside
a 512-byte tar block stops the run. A new medium must accept its
continuation header and at least one archive block. A fixed `-L` limit remains useful
if the media cannot report its end reliably.

This behavior is tested with simulated RMT and local tape responses and
a local filesystem that ran out of space. Standard streams as volumes
remain unsupported. [Legacy drive selectors](tape-selectors.md) only
choose a path.
Write numbered GNU or PAX labels on create with `-V`, and use
the same option to check each label on read. GNU tar 1.35 can reject a
PAX label-only volume separating the end markers, even in an archive it
wrote itself. `xct` accepts that layout and handles a repeated continuation
for the already-completed final member at that boundary. See
[archive labels](archive-labels.md).
Checkpoint actions and totals work across named volumes during creation,
listing, extraction, comparison, and append-family edits. Actions keep
one sequence and see the medium in use at that checkpoint. [Record counting](record-reporting.md)
explains GNU's handling of the first record after a switch.

Append, update, and concatenate scan to the first end block and rewrite
the record that contains it, preserving the preceding bytes. Keep
supplying later volume paths if the edit needs more room. GNU tar applies
`-L` to the bytes written during the edit, so the existing volume being
extended can end up larger than that limit. Earlier volumes are not
rewritten. You can supply just the last volume, even if it starts with a
GNU or PAX continuation. For example, `xct -rM -f last.tar new.txt`
appends without opening the earlier volumes. If the edit needs more
space, put the next writable path after the last existing one. As with
GNU tar, `-u` in this mode cannot compare timestamps for members whose
headers are on earlier volumes. List and extract still need the first
volume. If the last volume has no end marker or its continuation could
be mistaken for an ordinary member header or an end block, supply the
full set instead. Update honors subsecond PAX modification times and compares
legacy headers at whole-second resolution. With `-w`, append and update
ask about each operand as it is needed. For concatenation, `xct` retains the source archives'
end markers and adds continuation prefixes when a source member crosses
a volume boundary. Use `-i` to read beyond an embedded end marker. A full
`-iM` scan can prompt for another medium at the end, as GNU tar does.

Both GNU tar 1.35 and `xct` reject `--verify` (`-W`) with
`--multi-volume` (`-M`) before writing. Run a separate `xct -dM` with
the same volume paths to compare members against the source files.
Interchange has a remaining edge case when small volumes and long names
or link targets place continuation or extension records next to a volume
boundary. Some such sets also fail to round-trip with GNU tar alone.
Test a restore with the intended reader before relying on an interoperable
backup.

Use `-S` to preserve sparse files across volumes. Old GNU and PAX
0.0, 0.1, and 1.0 are supported, with holes preserved on filesystems that
support them. Continuations carry the number of stored bytes remaining,
with the offset measured from the full logical size. GNU tar can miscount
bytes if a volume change splits an inline PAX 1.0 sparse map. With `-L`,
`xct` changes media early when it can fit the entire map on the next
volume. When an archive written by `xct` still needs to split the map,
use `xct` to restore it.

Use `-g SNAPSHOT` with creation to make a full or incremental backup
across volumes. Supply each backup's volume set separately when restoring
with `-xGM`, starting with the full backup and then applying each delta
in order. Restore does not need the snapshot file. Directory moves,
deletions, and sparse files are supported across backup sets.

The snapshot is saved only after the volumes close successfully. Keep
the snapshot and volume number file separate from every archive path,
including paths chosen by a script. If a media change fails, a partial
volume set may remain, but the snapshot is not advanced.

`--backup` renames an existing local volume before opening its replacement.
It uses the same simple, numbered, or existing-name policy as
[single-volume backups](restore-policies.md). If opening the replacement
fails, `xct` tries to put the old file back without overwriting any file
that appeared in its place. An abort on a later volume does not roll back
earlier volumes or their backups. Append, update, and concatenate edit the
existing end volume in place and back up only later files they replace.
Tape devices and remote RMT media are not backed up.

Multi-volume deletion is unsupported. For local paths, `xct`
also refuses to overwrite a source file or a previously written volume in
the same run. Use a distinct path for each remote file. RMT cannot check
file identities on the server.
For ordinary GNU semantics and the continuation formats, see
[GNU tar's media chapter](https://www.gnu.org/software/tar/manual/html_chapter/Media.html).
