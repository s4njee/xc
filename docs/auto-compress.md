# Automatic compression in xct

On create, `-a` and `--auto-compress` choose a codec from the archive
name. The suffix is case-sensitive. For example, `.taz` means gzip and
`.taZ` means `compress`. The aliases are the same as in GNU tar 1.35.

| Codec | Suffixes |
| --- | --- |
| gzip | `.gz`, `.tgz`, `.taz` |
| bzip2 | `.bz2`, `.tbz`, `.tbz2`, `.tz2` |
| xz | `.xz`, `.txz` |
| Zstandard | `.zst`, `.tzst` |
| `compress` | `.Z`, `.taZ` |
| lzip | `.lz` |
| LZMA | `.lzma`, `.tlz` |
| lzop | `.lzo` |

If the name does not indicate a codec, including a `.tar` name or `-`
for stdout, `-a` leaves an explicit filter in place. If no filter was
specified, the output is plain tar. The last `-a` or `--no-auto-compress`
controls suffix selection. Neither cancels an explicit `-z`, `-j`, `-J`,
`--zstd`, or `-I` when suffix selection is disabled.

```sh
xct -caf archive.taz directory
xct -cazf archive.xz directory
xct -cazf archive.xz --no-auto-compress directory
```

These create gzip, xz, and gzip archives respectively. Supplying two
different explicit compressors on the command line is an error even
when `-a` could find a codec. Append, update, concatenate, and delete
ignore `-a`. A plain tar archive can be edited even if its name ends in
`.gz`, but an explicit compression flag is rejected for archive edits.

Named regular reads recognize a valid GNU or ustar header first, then
known compression signatures, then the name suffix. This uses the same
priority on RMT reads when a full header is available in the initial
read. `--no-auto-compress` does not disable this read-side detection.
Unusually short files and fragmented named inputs do not yet match all
of GNU tar's fallback diagnostics. Compressed stdin still needs a filter.

## Named pipes

Use an explicit filter when passing a named pipe to GNU tar so the
reader does not need to reopen the pipe after probing it. For example,
create the pipe and start the reader in one terminal, then run the
writer in another.

```sh
mkfifo backup.tgz
tar -xzf backup.tgz
```

```sh
xct -caf backup.tgz project
```

`xct` can also detect a compressed stream directly from the FIFO. It
retains the bytes already consumed by the probe, even if the signature
arrives across writes. `--test-label` can stop an external filter after
the header without waiting for the producer to close. A regular gzip
archive saved from a padded pipe and a padded gzip archive on stdin with
`-z` can both be read without treating the padding as another member.

On output, `xct` reblocks compressed FIFO data to the selected record
size. Like its tape and RMT writers, it pads Zstandard with a skippable
frame and leaves LZMA-alone unpadded. GNU tar's raw-zero padding can make
its own Zstandard and LZMA helpers reject an otherwise intact archive.
Neither tool can verify a write to a FIFO with `-W`. `xct` reports the
seek warning without opening the FIFO again or removing the sources.

## Verification and volumes

GNU tar 1.35 resolves `-a` after checking for incompatible options. `xct`
likewise rejects an explicit compression flag with `-W` or `-M`, but
accepts those combinations when a suffix selects the codec.

- With `-W`, both tools write the compressed archive and warn that they
  could not seek to verify it. `xct` retains the input files when this
  happens, even if `--remove-files` was requested.
- With `-M`, only the first volume is compressed. `-L` counts its tar
  bytes before compression. Subsequent volumes are plain tar regardless
  of their names. To restore an archive that spans volumes, decompress
  the first volume to a separate file before passing it and the remaining
  volumes to `-xM`. Neither tool automatically decodes that volume under
  `-M`. If the whole archive fits on the first volume, read it as a normal
  compressed archive without `-M`. This was checked against GNU tar on
  local files, remote files over RMT, and an emulated Linux SCSI tape.

```sh
xct -caM -b 20 -L 64M -f first.tgz -f second.tar project
gzip -dc first.tgz > first.tar
xct -xM -b 20 -f first.tar -f second.tar
```

[GNU tar manual](https://www.gnu.org/software/tar/manual/html_chapter/Formats.html)
