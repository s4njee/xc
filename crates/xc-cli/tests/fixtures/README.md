# Archive interoperability fixtures

These small archives are decoded from the libarchive v3.8.5 test fixtures, with
the archive bytes left unchanged. See the accompanying [upstream license](libarchive-COPYING).

| Local file | Upstream uuencoded file | Purpose |
| --- | --- | --- |
| `rar4.rar` | [test_read_format_rar.rar.uu](https://github.com/libarchive/libarchive/blob/v3.8.5/libarchive/test/test_read_format_rar.rar.uu) | Legacy RAR, including file data, directories and a symlink |
| `rar5.rar` | [test_read_format_rar5_compressed.rar.uu](https://github.com/libarchive/libarchive/blob/v3.8.5/libarchive/test/test_read_format_rar5_compressed.rar.uu) | RAR5 with a compressed member and an upstream reference CRC |
| `rar4-encrypted.rar` | [test_read_format_rar_encryption_data.rar.uu](https://github.com/libarchive/libarchive/blob/v3.8.5/libarchive/test/test_read_format_rar_encryption_data.rar.uu) | Unencrypted file names with encrypted member data |

RAR fixture tests use neither RARLAB nor 7-Zip at runtime.

`rmt-volume-writer.py` is the RMT server for a local test transport.
It simulates full media, positive short counts, and failed closes without
requiring tape hardware or a network connection.

`linux-tape-shim.c` is loaded by a dedicated integration test to exercise
record I/O, filemarks, and verification without a physical tape drive.
