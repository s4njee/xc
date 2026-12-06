# Block positions and seeking in xct

Use `-R` or `--block-number` to locate members and end markers in a tar
archive. The reported positions count 512-byte tar blocks, not the larger
records used for I/O. For compressed archives, positions refer to the
decompressed tar stream.

```sh
xct -tRf backup.tar
xct -xvRf backup.tar project/README
xct -cvRf backup.tar project
xct -tRf backup.tar --seek project/README
xct -tRf backup.tar --no-seek project/README
```

Ordinary create, append and verify use GNU tar's display conventions,
which can put the displayed position at a different point than a list
operation. GNU long-name records, PAX extended headers, and named
multi-volume reads are covered by differential fixtures. During creation
across volumes, GNU tar advances its write position for the failed record
attempt that triggers rollover. Consequently, a creation report is not
a physical offset in the files on disk. Tests cover rollover with GNU and
PAX archives, with and without volume labels. Some PAX layouts with small
volumes still report different write positions from GNU tar. With `-i`,
listing reports zero blocks and continues until EOF. On checksum errors
with `-R`, it reports where it resumes looking for the next header and
returns failure after the scan. Other damaged archive diagnostics are
still open.

For a regular uncompressed archive, `--seek` (`-n`) allows `xct` to skip
unwanted payload in whole records. This is the default when the input
can be sought. `--no-seek` forces sequential reads instead. Pipes,
compression decoders, and named multiple volumes still read through
the stream. Record skipping doesn't bypass member headers, and it
rejects seeks beyond the end of a file.

On seekable input, skipped records count toward `--totals` but do not
run checkpoint actions. This matches GNU tar 1.35 in the fixtures. A
Linux syscall check on a 32 MiB archive found 3 reads of the archive
with seeking and 516 with `--no-seek`, while both commands returned
the same final member. To repeat that check, use `strace -c -e read,lseek -P`
with the archive's absolute path, and list only a member placed after
a large payload.

## Record sizes and short reads

`-b N` sets the number of 512-byte blocks per I/O record. The default is
20 blocks. `--record-size=N` sets the same value in bytes and requires a
multiple of 512. The last of those options wins. The chosen size also
determines how far the last output record is padded.

```sh
xct -c -b 4 -f backup.tar project
xct -t --record-size=2k -f backup.tar
xct -cM --record-size=2k --tape-length=12b -f part1.tar -f part2.tar project
```

`--record-size` and `-L` (`--tape-length`) accept GNU tar's one-letter
units. `c` is one byte, `w` is two bytes, `b` is 512 bytes, and `B`, `k`,
and `K` are 1024 bytes. The larger binary units use `m` or `M`, `g` or
`G`, `t` or `T`, and `P`. A bare tape length is in KiB, unlike a bare
record size. Spellings such as `2KiB` or `2kB` aren't accepted. See
[GNU tar's blocking factor manual](https://www.gnu.org/software/tar/manual/html_node/Blocking-Factor.html).

For uncompressed named pipes and RMT streams, a short initial read can
be combined with subsequent reads while identifying the archive. After
that, `-B` (`--read-full-records`) combines fragments into full records.
Without `-B`, a short read on a 512-byte boundary is handled as its own
record, and a fragmented unaligned record can cause an error. Only full
records count toward read totals on these framed streams. Anonymous
stdin can still accept fragmented input. Linux tape reads can report a
short first record with `-v` or `--warning=record-size`. A normal read
consumes the current tape filemark so the next archive can be read from
a non-rewinding device. A label-only check can stop after the first header.
In an emulated Linux tape check with a single 2 KiB record and a 3 KiB
read size, both tools produced the same warning and extracted the data.
GNU tar 1.35 then reported a header error and exited with failure. `xct`
recognized the end marker in that record and exited successfully.

## Checkpoints while modifying an archive

```sh
xct -rWf backup.tar -b 20 --checkpoint=1 --checkpoint-action='echo=%s %u %T' --totals extra.txt
```

For `-r`, `-u`, and `-A`, checkpoint numbering continues from scanning
the old archive to writing the revised records and through any `-W`
read-back. It also continues through both phases of `-cW`.
`%s` shows the current direction. `%T` and `--totals` count only
records written by these commands, including the retained prefix of
the first rewritten record, without counting the unaffected records.
Seekable payload skips don't fire checkpoint actions. Concatenation
doesn't count reads from the input archives as destination checkpoints.

On a regular file, stdin, a seekable RMT archive, or local Linux tape,
`--delete` reports bytes read, rewritten, and deleted. `%T` shows all
three counters, with optional labels
in read, write, delete order. For example, `%{in,out,removed}T`.
The deleted count is GNU tar's record-accounting difference, not the
sum of deleted file sizes. Unchanged prefix records aren't counted as
writes. A missing member can leave a named archive unchanged even when
GNU accounting reports a record as deleted. With `-W`, `xct` verifies
from the start, so it can count more read-back records than GNU tar 1.35.

RMT deletion checks headers and end markers before making any writes.
That validation pass is not counted. The subsequent scan and rewrite
interleave their checkpoints as a seekable file does. On local tape,
checkpoint actions follow the actual I/O. The reads needed to stage
the original tape file come first, followed by the complete rewrite and
any verification reads. This ordering differs from GNU tar's in-place
deletion.

An unchanged update on direct tape still avoids rewriting the media,
even when a checkpoint is requested.

## Volume changes and label checks

Checkpoint numbering continues across volumes. An executable action
receives the current volume path in `TAR_ARCHIVE`. The write request
that finds a full volume still fires its checkpoint. Write totals count
only accepted bytes, including continuation headers, padding, and the
accepted part of a short write.

On input, the old volume's end-of-media request fires the checkpoint
that leads to the switch. As in GNU tar 1.35, an immediately available
full first record of the next volume is fetched as part of that request
and is left out of the read total. With `-B`, a record assembled from
short reads counts once it is complete.

`--test-label` checks only the records it needs to identify the label
and first member header, without scanning member payloads. Its hooks
receive `TAR_SUBCOMMAND=--test-label`. `xct` can also report the read total
for this command. GNU tar 1.35 aborts when asked for that total.

[GNU tar block and record documentation](https://www.gnu.org/software/tar/manual/tar.html)
