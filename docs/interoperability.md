# Interoperability tests

The Linux suite exchanges archives and checks their member names, payloads, or restored metadata. It uses independent programs to verify writes instead of relying on an `xc` round trip alone. The checked-in fixtures and reference programs are test inputs, not runtime requirements for built-in formats.

| `xc` format | Independent checks | Integration fixture |
| --- | --- | --- |
| tar, tar.gz, tar.bz2, tar.xz, tar.zst | GNU tar lists and extracts XC output. XC detects, lists, and extracts GNU output. A separate plain tar case checks an empty archive, a zero-byte member, and a 16 MiB member. | `gnu_tar_tar_stream_formats`, `gnu_tar_empty_and_large_members_interoperate` |
| Raw gzip, bzip2, xz, Zstandard | The standalone codec compresses input for XC and decompresses XC output. Neither side wraps the bytes in a tar container. | `raw_streams_roundtrip_via_pipes_and_reference_codecs` |
| Raw bz3 and tar.bz3 (experimental) | The upstream `bzip3` command and XC exchange raw bytes and tar archives through pipes. Separate tests check empty and multi-block streams, content detection, and corrupt-block rejection. | `bzip3_interoperates_with_upstream_cli`, `bzip3_raw_roundtrips_empty_and_multiple_blocks`, `bzip3_tar_supports_suffixes_pipes_and_content_detection`, `bzip3_rejects_bad_blocks_without_publishing_output` |
| ZIP and ZIP64 | Python's `zipfile` exchanges Stored and Deflate entries, including XC output on stdout. The fixtures cover UTF-8 names, Unix executable mode and symlink attributes, empty archives, 2,048 nonempty tiny files, forced ZIP64 fields, and XC's 65,536-entry ZIP64 output. | `zip_methods_and_zip64_interoperate_with_python`, `zip_many_tiny_files_interoperate_with_python`, `zip_writer_uses_zip64_when_member_count_exceeds_u16` |
| 7z | 7-Zip lists, verifies, and extracts XC's solid LZMA2 output. XC lists and extracts reference solid and non-solid archives. Fixtures also cover an empty archive, an empty directory, and symlink exchange. | `solid_and_non_solid_lzma2_interoperate_with_seven_zip` |
| RAR | With RARLAB installed, the two programs list and extract each other's RAR5 output, including UTF-8 names and empty directories. RARLAB also verifies XC output from stdout. Checked-in upstream RAR4 and RAR5 fixtures cover listing and extraction with no `rar` on PATH. | `rarlab_and_xc_extract_each_others_rar5_archives`, `rar_legacy_and_modern_reads_do_not_need_an_executable` |

| `xct` format or filter | Independent checks | Integration fixture |
| --- | --- | --- |
| GNU, ustar, v7, POSIX/PAX | GNU tar and XCT each create, list, and extract archives from the other. GNU and PAX cases use a name longer than 100 bytes. | `gnu_tar_format_headers_interoperate` |
| Old GNU and PAX sparse | Both writers and readers exchange sparse files, with PAX 0.0, 0.1, and 1.0 fixtures. | `gnu_tar_sparse_extents_in_both_directions` |
| gzip, bzip2, xz, Zstandard | GNU tar and XCT exchange streams and independently list and extract their payloads. | `gnu_tar_tar_stream_formats` |
| compress, lzip, lzma, lzop | With the corresponding helper installed, GNU tar and XCT exchange streams, list and extract with explicit flags on stdin, and extract a named archive by sniffing its bytes. | `gnu_tar_legacy_codecs_interoperate` |
| User-supplied compression | GNU tar and XCT exchange archives using `-I gzip`, with separate checks for command argument handling and child failures. | `gnu_tar_external_compression_streams` |
| GNU and PAX named volumes | GNU tar and XCT exchange numbered volumes in both directions, with list, extract, and compare coverage. | `gnu_and_pax_volumes_interoperate_in_both_directions` |

The suite also checks damaged archives. Python and XC both reject a ZIP with a bad CRC and a ZIP cut within the member body. 7-Zip and XC reject an archive cut just after the start header. GNU tar differential tests cover tar checksum recovery and read failures. Native decoder tests separately verify corrupt or truncated compressed data and check that a failed read does not publish a replacement file.

Run `cargo test --locked --all-targets -- --nocapture` to show skip reasons. The Ubuntu 24.04 CI job installs GNU tar 1.35, the standalone codecs, the legacy helpers, Python, and 7-Zip. RARLAB's executable is not installed by default. The suite explicitly reports if live RAR5 exchange is skipped, and the upstream RAR fixture tests still run. For an exact list of advertised actions and limitations, see [format support](formats.md) and the [GNU tar option inventory](xct-compatibility.md).
