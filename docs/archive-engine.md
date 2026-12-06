# Shared archive interface

The Rust archive engine keeps tar separate from gzip, bzip2, xz, and Zstandard. These filters operate on a byte stream and are also available to `xc compress` and `xc decompress` without tar. ZIP, 7z, and RAR handle their own entry codecs.

Each reader provides an `Entry` with a native path, member kind, size, mode, and optional mtime. Its `EntryContent` is a borrowed byte stream, so a caller can read part of a member without loading the archive or the whole file into memory. Extraction can use the same interface for sparse writes. Adapters consume unread data and handle format-specific validation before moving on. GNU tar headers and PAX attributes stay available to `xct` for its richer listing and restoration rules.

| Backend | Read access | Write access | Metadata contract | Live input progress |
| --- | --- | --- | --- | --- |
| Plain tar | Stream or seek over records on a suitable file | Direct byte stream | Links and native path bytes. Dialect and frontend policy determine extended metadata. | Per file. Hardlinks count once when written as links. |
| Compressed tar | Stream. Cannot seek over compressed payload records. | Direct byte stream through the selected filter | Same tar metadata contract | Per file, including when a filter buffers output |
| ZIP and ZIP64 | Seekable archive file | Direct byte stream | Unix modes, timestamps, and symlinks. No GNU/PAX restoration. | Per file |
| 7z | Seekable archive file | Stages compressed streams before writing the archive | Unix modes, timestamps, and symlinks. No GNU/PAX restoration. | Per file. Live ratio is unavailable while no bytes have been emitted. |
| RAR | Seekable archive file, with no helper required | Uses optional `rar` to stage, encode, and verify before copying to the destination | Reads link metadata. Writes regular files and directories with a subset of attributes. | Phases, then a final count. No reliable live per-file count. |

`xc` uses the capability description for stdin validation and whether to start with a known total. It publishes completed named archives via a same-directory temporary file. A failed write or interruption returns nonzero without publishing a partial named archive. Bytes already sent to stdout cannot be recovered. Both tools omit a redirected archive and its hardlinks from the input tree.

`xct` uses the same tar record-seeking capability and dialect metadata checks while retaining GNU-specific reporting, verification, and archive output policies. Neither frontend equates a named path with a seekable input. A named FIFO can carry compressed tar, but is rejected for seekable-container reads.

See [interoperability tests](interoperability.md) for the formats and actions exercised independently.
