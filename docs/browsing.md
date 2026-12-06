# Browsing archives

`xc_core::browse` lets an application show an archive's contents without
extracting it. `ArchiveIndex::open(path)` reads the archive's list of
entries once and keeps it.

| Format | What opening reads |
|---|---|
| ZIP | The central directory at the end of the file, read by xc itself. Member data is not read, except a symlink's target, which ZIP stores as its contents. |
| tar | Every header. An uncompressed tar seeks over member data. |
| Compressed tar (`.tar.gz` and the rest) | The whole archive, decoded once: a compressed stream has no way to skip ahead. |
| 7z, RAR | Every header, through libarchive, without reading member data. libarchive skips solid blocks while it lists them. |

A self-extracting ZIP (an executable with a ZIP appended) opens as a ZIP.
Split ZIP archives (`.z01`, `.zip.001`) fail with `UnsupportedFormat`.

## Entries

Each entry is an `EntryInfo`, identified by an `EntryId`. The ID is its
position in the archive, counting from zero, so it is also the original
order. Names come twice. `raw_name` is the bytes the archive stores, for
exact round trips. `name` is the name decoded as text for display.
Directory names never end in `/`.

A field the format does not store is `None`, never zero. A field the format
can store but this archive left out is `None` too.

| Field | tar | ZIP | 7z | RAR |
|---|---|---|---|---|
| `raw_name`, `name`, `kind`, `size` | yes | yes | yes | yes |
| `packed_size` | — | yes | — ¹ | — ¹ |
| `method` | — ² | yes | — ¹ | — ¹ |
| `crc32` | — ³ | yes, except AES-2 | — ¹ | — ¹ |
| `encrypted` | never | yes | yes | yes |
| `mode` | yes | from Unix systems | yes ⁴ | yes ⁴ |
| `uid`, `gid` | yes | Info-ZIP Unix extra fields | — | when stored ⁴ |
| `user`, `group` | yes | — | — | when stored |
| `modified` | yes, PAX to the nanosecond | extended timestamp or NTFS; otherwise the MS-DOS time, read as local time | yes | yes |
| `accessed` | PAX or GNU | NTFS, Unix extras | when stored | when stored |
| `changed` | PAX or GNU | — | when stored | when stored |
| `created` | PAX `LIBARCHIVE.creationtime` | NTFS, extended timestamp | when stored | when stored |
| `link_target` | symlinks and hard links | symlinks | symlinks | symlinks |
| `sparse` | GNU and PAX sparse members | — | — | — |
| `comment` | PAX `comment` | yes | — | — |

1. 7z and RAR store these, but libarchive does not report them.
2. A tar compresses the whole archive, not each member: see the archive's
   `Filter`.
3. A tar's checksums cover its headers, not member data.
4. As libarchive reports it. libarchive cannot tell an owner ID of zero from
   no owner ID, so a RAR ID of zero counts only when the entry also has an
   owner name.

ZIP names have extra handling:

- An Info-ZIP Unicode path extra field gives the name. It is used only
  while its CRC still matches the stored name.
- A comment that has a Unicode comment field uses that field too.

Fixtures for each format pin the table in `crates/xc-core/tests/browse.rs`.

## Opening

`ArchiveIndex::open` runs on the calling thread. Run it inside
`cancel::scope` to cancel it. `open_with` also reports to a `Progress`: a
`Scanning` phase, then the bytes of the archive read so far.

`EntryInfo` serializes to JSON like every other engine type:

```json
{"id": 0, "raw_name": [100, 105, 114], "name": "dir", "kind": "directory",
 "size": 0, "packed_size": 0, "method": {"method": "stored"}, "crc32": 0,
 "encrypted": false, "mode": 493, "uid": null, "gid": null, "user": null,
 "group": null, "modified": {"seconds": 1577934246, "nanoseconds": 0},
 "accessed": null, "changed": null, "created": null, "link_target": null,
 "sparse": false, "comment": null}
```
