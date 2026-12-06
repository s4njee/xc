# 0003 — Format backends

Accepted 2026-12-06. Backlog: FND-2, PLT-2, ENC-1, ENC-2, CRT-4, FMT-2.

## Context

Tar and its codecs are implemented in Rust. ZIP, 7z and RAR are read, and ZIP
and 7z are written, through the system libarchive. RAR is created through
RARLAB's `rar`. libarchive reads many more formats than the engine exposes,
but it cannot write encrypted 7z, its ZIP encryption support is limited, and it
cannot edit an archive in place.

## Decision

- **Reading.** libarchive stays the reader for ZIP, 7z, RAR and the read-only
  formats of FMT-2. It is vendored and linked statically (PLT-2), behind the
  `libarchive` Cargo feature, which is on by default.
- **Writing.** Chosen per feature, recorded in the story that adds it.
  Expected: the `zip` crate for ZIP AES and in-place edits (ENC-2, CRT-4) and
  `sevenz-rust2` for 7z AES (ENC-2). libarchive keeps writing what it writes
  today until a story replaces it.
- **RAR creation** stays an optional external helper behind the `rar-create`
  feature. RARLAB is never bundled.
- **MSRV.** Raising the minimum Rust version from 1.85 to what
  `sevenz-rust2` needs (1.93) is acceptable for the first GUI-era release.

## Consequences

- One format may have two backends (libarchive reads, a Rust crate writes).
  Interoperability tests cover each pair in both directions.
- The capability description (API-8) reports what the built engine can do per
  format, because features and backends can differ between builds.

## Alternatives considered

- **Pure Rust readers for everything.** Fewer C dependencies, but no
  maintained Rust crate reads RAR5 or covers FMT-2's formats.
- **libarchive for writing too.** Keeps one backend, but blocks encryption
  and in-place editing.
