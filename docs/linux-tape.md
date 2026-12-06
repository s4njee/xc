# Direct Linux tape devices

`xct` supports named Linux tape devices such as `/dev/nst0` with
`-f`. It transfers whole physical records, so a tar header, codec
probe, or compression write does not become a separate tape record.
Its reader stops at the filemark and does not start reading the next
tape file. Select a blocking factor that can read the tape's records.
`xct` does not change the drive's block size or density settings.

```sh
xct -cWf /dev/nst0 -b 20 tree
xct -tf /dev/nst0 -b 20
xct -cM -f /dev/nst0 -b 20 tree
```

Position the tape before starting each operation. A non-rewinding
device does not automatically return to the beginning after closing.
Use the drive's tape-control utility to position it before re-reading
an archive.

Single-volume creation, listing, extraction, comparison, and label
checks use the tape driver directly. Single-volume compression uses the
same physical record buffering. `-W` on an uncompressed write records
the starting tape file number with `MTIOCGET`, rewinds on the original
descriptor with `MTREW`, then uses `MTFSF` for a later file. It compares
the archive and checks the
read-back byte count. If the drive cannot report the starting tape
file number or return to it, verification is skipped with a warning
and sources requested for removal are retained.

On a named tape device, `-r`, `-u`, `-A`, and `--delete` mutate one
uncompressed archive. Position the drive at the start of the tape file
and use the archive's blocking factor. Append, update, and concatenate
rewrite from the physical record containing the first tar end marker,
using the drive's record backspace operation (`MTBSR`). Concatenation
copies the appended tar records as-is, so `-i` reads past any internal
end markers.

`--delete` first copies the archive through its end markers to a temporary
file. It needs that much free space in the temporary directory (`TMPDIR`
if set). It records the tape file number before reading, then rewinds and
returns to that file before rewriting it with the retained members. It
rejects nonzero data after the end markers, including concatenated tar
archives, before writing. Rewriting any tape file can discard subsequent
tape files on the medium.

With checkpoints enabled, tape deletion reports the staging reads
first, including the attempt to read the filemark. The write phase
counts every rewritten record. `-W` adds read-back checkpoints on the
same descriptor. If nothing is removed, staging doesn't write to the
tape.

Uncompressed `-M` archives can span different drives or different
media in the same drive. When using one drive, specify it once with
`-f` and use the volume prompt or `-F` to change the medium.
`-L` sets a fixed maximum when the drive's end-of-media indication
is unreliable. The old device is closed before the next volume opens.
See [volume behavior and restrictions](multi-volume.md).

Append, update, and concatenate backspace the physical record containing
the first tar end block on the final medium. The original prefix of that
record is preserved, and earlier media are opened and scanned without
rewriting them. Multi-volume deletion and verification, RMT access to physical tape,
and tape devices redirected through `-f -` are outside this support.
CLI fixtures simulate the tape system calls and check blocking,
filemarks, verification failures, a same-drive media change, and
mutation on fixed and variable blocks. A separate Linux guest test
used the kernel's SCSI tape driver with an emulated iSCSI tape target
to verify single-volume exchange with GNU tar 1.35, same-descriptor
verification, consecutive tape files, gzip, multi-volume reads, and
all four single-volume mutations. A second-file test verified deletion
and append with read-back without altering the preceding tape file.
Multi-volume append was cross-read with GNU tar with fixed and variable
tape blocks using the same Linux iSCSI setup. Old GNU and PAX sets were
also extended by supplying only the final tape with a continuation.
Sparse members spanning two volumes were restored in both directions
with variable tape blocks, with the holes preserved.
A full backup and delta also shared an incremental snapshot between GNU
tar and `xct`. Restoring the two tape sets retained renamed contents
and removed a deleted file.
Interactive creation across two drives was checked by restoring only
the approved member with GNU tar.
No physical tape hardware was used.

[Linux SCSI tape driver documentation](https://www.kernel.org/doc/html/latest/scsi/st.html)
