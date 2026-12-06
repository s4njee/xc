# Format and stream support

## `xc`

| Format | Create | List and extract | Stream support |
| --- | --- | --- | --- |
| tar | Built in | Built in | stdin and stdout |
| tar.gz | Built-in gzip filter | Built in | stdin and stdout |
| tar.bz2 | Built-in bzip2 filter | Built in | stdin and stdout |
| tar.bz3, tbz3 | Experimental bzip3 filter | Detects the bzip3 magic | stdin and stdout |
| tar.xz | Built-in xz filter via liblzma | Built in | stdin and stdout |
| tar.zst | Built-in Zstandard filter | Built in | stdin and stdout |
| ZIP and ZIP64 | Libarchive with Deflate or stored entries | Libarchive | stdout creation only |
| 7z | Libarchive with solid LZMA2 | Libarchive, including non-solid LZMA2 | stdout creation only. Output may be staged |
| RAR | Optional RARLAB `rar` executable writes RAR5 | Libarchive reads legacy RAR and RAR5 | stdout creation only. Inputs and output are staged |
| Raw gz, bz2, xz, zst | `xc compress` | `xc decompress`, not archive listing | stdin and stdout |
| Raw bz3 | Experimental `xc compress --format bz3` | `xc decompress`, not archive listing | stdin and stdout |

An explicit `--format` wins over the output suffix. Listing, extraction,
and raw decompression identify the input format from its bytes. ZIP, 7z,
and RAR reads need a named, seekable archive file and a UTF-8 locale. Use
`--format` to select one of those writers when sending its output to
stdout.

The [experimental bzip3 build](install.md#experimental-bzip3) uses upstream's
CLI file format, not its one-shot library frame. Each input is one stream.
For bzip3, `--level` sets the block size in MiB (1–32, default 16). Reads
reject a stream that declares a block size greater than 32 MiB. Blocks
have individual checksums, but the file format has no footer or block
count, so it cannot detect truncation exactly at a block boundary.

The ZIP and 7z methods listed above are the tested baseline, not a
promise about every codec available in a system libarchive. Encrypted,
split and self-extracting containers are unsupported. The RAR writer
does not accept symlinks. See [container details](container-backends.md)
for the differences in metadata, staging, and progress.

## `xct`

| Tar format or filter | Support |
| --- | --- |
| GNU, ustar, v7, and POSIX/PAX | Create and read ordinary files, directories and links |
| Old GNU and PAX sparse | Read and write supported sparse records, including PAX 0.0, 0.1 and 1.0 |
| gzip, bzip2, xz, Zstandard | Native filters work with files and streams. For a compressed archive on stdin, specify the filter |
| bzip3 | With the experimental build, named reads detect `BZ3v1`. There is no bzip3 flag or `-a` suffix mapping. Use `-I bzip3` for explicit filtering with the external command |
| compress, lzip, lzma, lzop | Optional executable matching the selected legacy filter |
| User-supplied compression | `-I COMMAND` |
| Archive mutation | Single-volume uncompressed archives on named regular files, seekable RMT archives, or [local Linux tape](linux-tape.md). Concatenation preserves the input archives' end markers. Use `-i` to read past them. `--delete -f -` also supports a single uncompressed stream |
| Multiple volumes | Named GNU and POSIX/PAX volumes on regular files, local Linux tape devices, or RMT servers |
| Local Linux tape | [Record I/O for named devices](linux-tape.md), including single-volume mutation and verification and uncompressed multi-volume archives |
| ZIP, 7z, RAR | Use `xc` instead |

`xct` is a GNU tar 1.35 command-line compatibility preview. The
[compatibility inventory](xct-compatibility.md) describes option and
operation restrictions. The tar format does not in itself promise
matching behavior for a physical tape device, remote archive or
arbitrary metadata.

See the [shared archive interface](archive-engine.md) for the backend contracts and the [interoperability matrix](interoperability.md) for the independent programs and fixtures used to verify them.
