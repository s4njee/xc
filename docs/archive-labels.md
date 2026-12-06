# Archive labels in xct

```sh
xct -cf release.tar --label='release 2026-12' project
xct --test-label -f release.tar
xct -tf release.tar --label='release *'
xct -xf release.tar --label='release *' -C destination
```

On create, `-V` or `--label` writes an archive label. GNU format uses
a separate volume header. POSIX/PAX stores the label as a global header
attribute. A label is metadata, not a file that extraction restores.
On read or mutation, `--label` is a glob that must match the archive
label before the operation proceeds. Named multi-volume archives check
each volume, and `--label` can select the base label without its
automatic ` Volume N` suffix.

`--test-label` reads only the leading headers needed to inspect the
label, not member payloads. It prints the label if given no operands.
When given operands it exits with status 0 if any matches, or 1 if
none do. Use `--wildcards` to give the operands glob semantics and
`-v` to print the actual label and a mismatch message. A missing
archive, invalid header, or failure of a separate `--label` guard
returns a failure status rather than a match result. Compressed archives
are supported, including streams with an explicit decompression flag.

```sh
xct --test-label -f release.tar --wildcards 'release *'
xct -rf release.tar --label='release *' added.txt
```

You can write labels for each named volume with `-M` or `-L`. GNU-format
labels are limited to 99 bytes, or 81 with volume numbering. Use the
same volume settings and names when reading a split archive. The standard
multi-volume restrictions still apply. GNU tar 1.35 sometimes rejects even
its own PAX archives if a label-only final volume separates the two zero
end markers. `xct` reads that layout. To exchange such an archive with
GNU tar, rewrite it with a different volume size or write it in GNU format.

Deleting members from a PAX archive without a `--label` guard drops the
global label, as GNU tar 1.35 does. To preserve that label, supply the
matching guard when deleting. As with GNU tar, checking a PAX label
with `-V` consumes its initial global header without applying its other
defaults to members. See [PAX options](pax-options.md) for the details of
global attributes during mutation.

The tests compare archive headers, listing, matching, and mutation
against GNU tar 1.35 and exchange named volumes in both directions.
[GNU tar's volume label reference](https://www.gnu.org/software/tar/manual/html_chapter/Media.html)
