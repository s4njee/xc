# ZIP, 7z, and RAR backends

All three containers require a named, seekable file for reads. The CLI does
not spool stdin for them. All three can write to stdout. The adapters report
codec errors on stderr, never as part of stdout archive bytes. Extraction uses
the same Rust destination policy as tar. This does not imply identical
metadata preservation across formats.

| Container | Output | Input and limits |
| --- | --- | --- |
| ZIP | Libarchive writes Deflate by default and stored entries with `--level=0`. ZIP64 is automatic when sizes or entry counts require it. | Stored, Deflate, and ZIP64 are exercised independently. Other methods depend on the installed libarchive build and are not guaranteed. An unsupported method reports an error instead of falling back to a different codec. |
| 7z | Libarchive writes solid LZMA2. It stages compressed streams in an internal temporary file to assemble the final archive, so stdout may remain quiet during compression. | Both solid and non-solid LZMA2 are exercised independently. Other codecs and dictionary limits are determined by libarchive and its linked decoders. There is no `xc` dictionary-memory budget. |
| RAR | A separately installed RARLAB `rar` writes the archive. The adapter verifies it with `rar t` before publishing. Only regular files and directories can be staged for creation, and not all Unix metadata are copied. | Libarchive reads single-volume legacy RAR (the RAR4 generation) and RAR5 without the external tool. Validated cases include directories, regular files and a legacy symlink. |

Encrypted, split and self-extracting archives are not supported.

## Why use libarchive for 7z?

The `sevenz-rust2` upstream crate supports solid and non-solid 7z and exposes
Rust reader/writer APIs. The upstream 0.27 manifest requires Rust 1.93, above
this project's 1.85 toolchain floor. Retaining the same libarchive backend
used for ZIP and RAR reads also keeps the two verified 7z modes on the same
extraction and error path. Revisit the native Rust backend if the project
raises its MSRV or needs application-managed dictionary budgets.
[sevenz-rust2 source](https://github.com/hasenbanck/sevenz-rust2)
[sevenz-rust2 manifest](https://raw.githubusercontent.com/hasenbanck/sevenz-rust2/main/Cargo.toml)

Libarchive's 7z writer consumes input in per-entry chunks, which allows
`xc` to count input bytes against real file sizes even though the solid
encoder has not emitted a complete archive. During buffering the live ratio
may be unavailable. The final ratio includes headers and is measured after
finalization. The compressed staging file and encoder memory are separate
from the Rust input buffer. ZIP also keeps central-directory metadata until
finalization, so its memory use can grow with entry count.
[Libarchive 7z writer](https://github.com/libarchive/libarchive/blob/v3.8.5/libarchive/archive_write_set_format_7zip.c)
[Libarchive ZIP writer](https://github.com/libarchive/libarchive/blob/v3.8.5/libarchive/archive_write_set_format_zip.c)

RARLAB does not provide reliable per-file byte counts to this adapter. RAR
creation uses temporary disk space for the staged inputs and the completed
archive. A named destination additionally uses a same-directory temporary
file during publication. The progress display therefore reports phases
while RARLAB runs and reports the payload-to-archive sizes after validation.
[Official RARLAB downloads](https://www.rarlab.com/download.htm)

## Checks

- Python's `zipfile` writes and reads the ZIP fixtures independently. The
  ZIP64 tests verify 64-bit size fields and a real 65,536-entry central
  directory without needing large source files.
- The 7-Zip tests verify solid and non-solid reference archives with multiple
  files, as well as independent verification and extraction of `xc` output.
- Checked-in [legacy and modern RAR fixtures](../crates/xc-cli/tests/fixtures/README.md)
  exercise both readers with no `rar` on PATH. If RARLAB is installed, the
  suite also exchanges RAR5 archives in both directions. A fake helper
  exercises cancellation and output preservation independently of RARLAB.
