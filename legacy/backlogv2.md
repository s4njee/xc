# xc — archive product backlog v2

Stories that grow `xc` from a capable v1 CLI into a **feature-complete,
approachable archiver and dependable backup tool**. The product questions for
this backlog are:

> Can I trust `xc` to create, inspect, verify, and restore real archives without
> losing data, metadata, restore control, or a usable recovery history?
>
> For an ordinary archive task, is `xc` the obvious command to reach for instead
> of reconstructing a `tar` invocation from memory or a search result?

This replaces benchmarking as the product focus. The existing `xc bench`
command may remain, but new benchmark features and comparative performance work
belong in [BENCHMARKS-BACKLOG.md](BENCHMARKS-BACKLOG.md), not here.

## Starting point (as of 2026-08-30)

The core is already useful:

- create, extract, list, and test modes
- tar, tar+zstd, tar+gzip, tar+xz, raw zstd/gzip/xz, and 7z
- format inference plus magic-byte detection
- deterministic source ordering and atomic archive creation
- excludes, `-C`, `--strip-components`, symlinks, tar hard links, and `--remove`
- rejection of absolute paths, `..`, and link escapes during extraction
- interoperability tests against common system tools

The largest remaining risks are product risks, not codec-speed questions:

| Gap | User-visible consequence |
|---|---|
| Extraction overwrites by default and writes directly into the destination | A restore can destroy newer files or leave a half-restored tree |
| Create can succeed with skipped inputs | An archive may look successful while silently being incomplete |
| Archive members are validated while they are being written | A malicious or corrupt late entry can fail after earlier entries changed disk |
| Metadata fidelity is only partial and platform-dependent | Ownership, timestamps, ACLs, xattrs, sparse layout, and link behavior can drift |
| No ZIP, bzip2, or encrypted-archive workflow | Common archives still require another tool |
| No stdin/stdout, member selection, or files-from workflow | `xc` is awkward in scripts and for partial restores |
| No backup history, retention, catalog, or restore drill | A pile of tar files is not a dependable recovery system |
| No consistent-live-source workflow | Databases and actively changing trees cannot be backed up with confidence |
| Common create flows require choosing both a destination suffix and codec details | A user still has to understand the machinery before getting an archive |
| Extraction defaults to the current directory in the shortest form | The easiest command is not the safest or most predictable restore experience |
| Help and output describe flags and formats more readily than user goals | Users must translate “pack this,” “look inside,” or “restore one file” into tool vocabulary |
| Tests and release artifacts are not yet cross-platform product gates | “Works on this checkout” is not the same as a dependable app |

## What “feature complete” means

The v2 release gate is satisfied when all P0 and P1 stories are complete and:

1. **Safe:** untrusted archives cannot escape the destination, exhaust resources
   without an explicit opt-in, or overwrite files without a stated policy.
2. **Complete:** a successful create means every requested source was archived;
   partial archives are explicit and machine-detectable.
3. **Faithful:** regular files, directories, links, permissions, timestamps, and
   supported extended metadata round-trip according to a documented contract.
4. **Practical:** users can select members, pipe data, supply large file lists,
   inspect archive metadata, and handle conflicts non-interactively.
5. **Compatible:** the common open formats in the v2 matrix round-trip and
   interoperate on Linux, macOS, and Windows.
6. **Shippable:** releases are reproducible enough to audit, installable without
   a Rust toolchain, documented, and covered by recovery and security tests.
7. **Recoverable:** backups have an explicit history, retention policy,
   verification record, and documented path back to a complete restore.
8. **Approachable:** the common pack, inspect, verify, and unpack paths each have
   one memorable command, useful defaults, visible outcomes, and errors that
   teach the next action without requiring knowledge of tar or codec flags.

Priority is part of the story ID: P0 blocks a safe beta, P1 blocks v2, and P2 is
post-v2 depth. Sizes are S / M / L. IDs are stable; ordering is given in
*Delivery slices*.

---

## E0 — The reason to reach for xc instead of tar

These stories are not cosmetic polish. They define the default path through the
capabilities elsewhere in this backlog: intent-first commands, safe destination
choices, outcome-based compression, understandable feedback, and a measurable
first-use advantage. Advanced flags remain available, but users should not need
them for ordinary work.

Implementation note (2026-08-30): the current pass adds the canonical
`pack`/`unpack`/`check` paths, isolated destination inference, reversible raw
single-file naming, versioned compression profiles with `--explain`,
task-oriented help and parser recovery, interactive preflight/receipts, a
tested migration map, and a no-telemetry usability-study protocol. The A47
release gate remains open until the protocol has real external participant and
conformance results; this repository does not claim those measurements exist.

### A41 — Intent-first command surface · P1 · M

**As a** user who thinks “pack,” “look inside,” “check,” and “unpack”  
**I want** commands named after those tasks  
**so that** I do not have to remember tar modes, flag clusters, or option order.

Acceptance:

- `xc pack`, `xc unpack`, `xc list`, `xc info`, and `xc check` are the canonical
  task vocabulary; existing create/extract/list/test spellings remain supported
  with one documented mapping
- Every canonical command has a short synopsis that fits on one terminal screen
  and leads with two copyable common examples before listing advanced options
- Options work before or after ordinary operands where ambiguity is avoidable;
  `--` always provides a literal boundary for unusual filenames
- Ambiguous invocations fail before any write and show the two most likely
  interpretations as complete commands; xc never guesses between pack and unpack
  when the guess could write to disk
- CLI parsing tests cover the canonical forms, legacy forms, interspersed options,
  filenames beginning with `-`, and every ambiguous boundary

### A42 — Destination-free pack and isolated unpack · P1 · M

**As a** user doing the most common archive operation  
**I want** xc to choose a safe, unsurprising destination  
**so that** I can pack or unpack with one operand and no naming ceremony.

Acceptance:

- `xc pack photos/` creates `photos.tar.zst`; the one-source rule strips a
  trailing separator and handles files, hidden names, and compound suffixes
  consistently
- With multiple sources and no `--output`, xc derives a deterministic name from
  the current directory and prints it before walking; `--output PATH` is always
  available when the chosen name is not desired
- `xc unpack photos.tar.zst` creates an isolated `photos/` destination beside the
  archive; `--here` is the explicit spelling for restoring into the current
  directory and `--output DIR` selects another destination
- Derived destinations never overwrite an archive or reuse a non-empty restore
  directory; collisions produce a suggested available name and an explicit
  `--output` command rather than silently adding an arbitrary suffix
- Raw single-file compression/decompression follows the same reversible naming
  rules, and `--dry-run` reports every inferred path without creating it

Depends: A1, A17.

### A43 — Goal-oriented compression profiles · P1 · M

**As a** user who cares about time, size, or compatibility  
**I want** to choose an outcome rather than a codec tuning recipe  
**so that** I do not need to know zstd levels, thread flags, or tar suffixes.

Acceptance:

- `--profile {fast,balanced,small,portable}` is the stable user-facing choice;
  `balanced` is the default for destination-free pack
- Each profile documents its promise in user terms—relative time, expected size,
  compatibility, memory ceiling, and metadata trade-offs—without making
  unsubstantiated universal speed or ratio claims
- An explicit output suffix constrains the container/codec; the profile selects
  compatible settings and rejects impossible combinations with a useful
  alternative
- Expert codec, level, and thread flags override profile components predictably;
  `--explain` prints the resolved format, level, threads, metadata policy, and
  the reason for each non-default choice
- Profile behavior is versioned and covered by fixtures so an upgrade cannot
  silently change a scripted archive's format or safety properties

### A44 — Human-readable plan, progress, and completion receipt · P1 · M

**As a** user waiting on an archive operation  
**I want** to know what xc will do, whether it is healthy, and what happened  
**so that** I do not have to infer success from silence or decode verbose tar output.

Acceptance:

- On an interactive terminal, xc prints a compact preflight summary with action,
  source count, detected/selected format, destination, overwrite/conflict policy,
  and notable safety exceptions before long-running work begins
- Progress names the current phase and reports entries, logical bytes, elapsed
  time, and ETA only when the estimate is sufficiently stable; output remains
  one-line and screen-reader-friendly when animation is disabled
- Success ends with a receipt containing the destination, archive/restored size,
  elapsed time, warnings/skips, and one relevant next command such as `xc check`
  or `xc unpack`
- Member names and control characters are escaped safely, terminal width and
  `NO_COLOR` are honored, and secret-bearing inputs are never echoed
- `--quiet`, non-TTY, and JSON modes retain the A18 stdout/stderr and exit-code
  contracts; snapshot tests cover narrow terminals, redirected streams, warnings,
  partial results, and fatal failures

Depends: A16, A17, A18.

### A45 — Errors that teach the next command · P1 · S

**As a** user whose first command is imperfect  
**I want** the error to identify my intent and offer a safe correction  
**so that** recovery takes one edit instead of a trip to tar documentation.

Acceptance:

- Unknown commands/options suggest only valid near matches and show the relevant
  subcommand synopsis rather than the global flag wall
- Common mistakes—reversed source/output, missing source, archive suffix mismatch,
  non-empty restore destination, and a pasted tar flag cluster—produce a concise
  explanation plus at least one copyable xc command
- Suggestions quote platform-valid paths safely and never include passwords,
  environment values, or an overwrite/`--allow-partial` escape hatch the user did
  not request
- Multiple independent preflight problems are reported together when safe, so
  users do not have to fix one argument per invocation
- Golden tests assert message structure and remediation commands separately from
  incidental OS error prose

Depends: A18, A41, A42.

### A46 — Help organized around jobs, not formats · P1 · S

**As a** new or infrequent user  
**I want** built-in guidance for the job in front of me  
**so that** I can succeed without reading a compression-format manual.

Acceptance:

- Bare `xc` and `xc help` show the five core jobs with one example each; detailed
  codec switches live under advanced help rather than dominating the first page
- `xc help examples` covers “pack this folder,” “see what is inside,” “check it,”
  “restore safely,” “restore one file,” and “send over SSH” using commands tested
  in CI
- Help explains the safe defaults at the point they matter: isolated extraction,
  keep-existing conflicts, transactional writes, and complete-or-fail creation
- Searchable man pages, shell completion descriptions, and `--help` use the same
  generated source so terminology and defaults cannot drift
- Documentation begins with outcomes and profiles, then exposes the format matrix
  and expert controls for users who need them

Depends: A31, A32, A41, A42, A43.

### A47 — Tar migration proof and usability release gate · P1 · M

**As a** tar user evaluating xc  
**I want** an honest, testable account of what becomes easier and what changes  
**so that** I can adopt xc without sacrificing interoperability or control.

Acceptance:

- A task-based migration table maps the 15 most common tar create/list/test/extract,
  compression, exclude, pipeline, and selective-restore recipes to canonical xc
  commands and calls out semantics that intentionally differ
- `xc`-created tar-family archives in those recipes are opened by the conformance
  tools from A30; “easier than tar” never implies a proprietary archive format
- Usability tests cover first-time pack, inspect, check, isolated unpack, conflict
  recovery, and one-file restore with participants who are not project contributors
- The v2 gate requires at least 80% first-attempt completion for the five core jobs
  without codec flags, and every observed destructive misunderstanding becomes a
  CLI, help, or regression-test change before release
- No usage telemetry is collected by default; study scripts, anonymized task
  definitions, success criteria, and aggregate results are checked in so the
  claim can be repeated rather than asserted in marketing copy

Depends: A30, A32, A41–A46.

---

## E1 — Safe and recoverable restores

### A1 — Explicit extraction conflict policy · P0 · M · Done (2026-08-30)

**As a** user restoring into a non-empty directory  
**I want** an explicit rule for existing paths  
**so that** a restore never destroys data by surprise.

Acceptance:

- Default is `--keep-existing`; conflicts are reported and produce exit 2
- `--overwrite`, `--overwrite-if-newer`, and `--fail-on-conflict` are mutually
  exclusive; `--force` remains a create/raw-output concern and is not an
  ambiguous alias for recursive overwrite
- Conflicts cover file/file, file/directory, directory/file, and link cases
- Interactive and non-interactive behavior is identical unless `--interactive`
  is explicitly supplied
- Dry-run reports every planned write, skip, replace, and type conflict
- Tar, 7z, ZIP (when added), and raw streams use the same policy engine

### A2 — Transactional extraction and cleanup · P0 · L · Done (2026-08-30)

**As a** user extracting a corrupt archive  
**I want** the destination left unchanged on failure  
**so that** I never have to guess which files are trustworthy.

Acceptance:

- Default extraction stages writes beside the destination and commits only
  after the full archive verifies
- Failure, Ctrl-C, decode error, full disk, and permission error remove staging
  artifacts and preserve pre-existing paths
- `--in-place` is an explicit lower-disk-space escape hatch and warns that
  rollback is unavailable
- Commit behavior is documented for same-filesystem and cross-filesystem targets
- Recovery tests inject failures before the first member, mid-file, between
  members, and during commit

Depends: A1.

### A3 — Validate before materializing · P0 · L · Done (2026-08-30)

**As a** user opening an untrusted archive  
**I want** its member plan checked before files appear  
**so that** a late unsafe entry cannot leave an earlier partial restore.

Acceptance:

- Build a bounded member plan containing normalized path, type, declared size,
  link target, and conflict outcome before commit
- Reject absolute paths, parent traversal, Windows drive/UNC prefixes, NULs,
  reserved device names, duplicate normalized paths, and unsafe links
- Detect case-fold and Unicode-normalization collisions on filesystems where
  distinct archive names resolve to the same output path
- Forward-only formats may spool to a controlled temporary file; memory use is
  bounded and documented
- `-t` runs the same structural validation without writing

Depends: A1. Complements A2.

### A4 — Race-resistant filesystem writes · P0 · L · Done (2026-08-30)

**As a** user extracting into a directory another process can modify  
**I want** path checks to remain true at write time  
**so that** a symlink swap cannot redirect output after validation.

Acceptance:

- Extraction resolves members relative to an opened destination directory, not
  by repeatedly trusting ambient path strings
- Directory traversal does not follow untrusted symlinks; use platform-native
  no-follow/open-relative primitives where available
- Replacement is atomic per file and never truncates a conflict before policy
  approval
- Adversarial tests repeatedly swap parent directories and symlinks during
  extraction and cannot produce writes outside the destination
- Unsupported platforms fail closed or clearly document the weaker guarantee

Depends: A1, A3.

### A5 — Resource limits and archive-bomb defense · P0 · M

**As a** user inspecting or extracting an untrusted archive  
**I want** bounded resource use  
**so that** a tiny input cannot consume all disk, memory, or time unnoticed.

Acceptance:

- Limits exist for total expanded bytes, member count, single-member size,
  path length, nesting/layer count, and temporary-disk use
- Sensible defaults protect interactive use; `--limits none` is an explicit
  opt-in and individual limits are configurable
- Before extraction, print declared output size and required temporary space
  when the format provides enough information
- Streaming formats enforce actual bytes even when headers lie
- Limit failures are exit 4, name the exceeded limit, and roll back under A2
- Tests cover expansion bombs, huge sparse declarations, endless/invalid
  streams, and member-count floods

### A6 — Special-file policy · P0 · S

**As a** user handling archives containing devices, FIFOs, sockets, or unknown
member types  
**I want** a safe default  
**so that** extraction never creates privileged filesystem objects implicitly.

Acceptance:

- Special files are skipped by default with exit 2 and an exact reason
- `--special-files` is explicit, privilege-aware, and limited to supported
  platforms
- Create follows the same policy and never stores live socket contents
- List and test identify unknown member types without creating them

---

## E2 — Complete and faithful archive creation

### A7 — Fail closed on unreadable or changing sources · P0 · M · Done (2026-08-30)

**As a** user creating an archive  
**I want** success to mean all requested data was captured consistently  
**so that** I do not discover omissions during a restore.

Acceptance:

- Default create aborts and removes the temporary archive on any unreadable,
  vanished, replaced, or short-read source
- `--allow-partial` preserves the current skip-and-exit-2 behavior and writes a
  machine-readable omission report
- Detect size/identity/mtime changes between walk and completed read; policy is
  `fail`, `warn`, or bounded `retry`, defaulting to fail
- A partial archive is never committed under the requested destination unless
  `--allow-partial` was explicitly supplied
- `--remove` is forbidden after partial or mutation-detected creates

### A8 — Metadata contract and restore controls · P0 · M · Done (2026-08-30)

**As a** user round-tripping a filesystem tree  
**I want** predictable metadata preservation  
**so that** restored data behaves like the source.

Acceptance:

- Document preservation per format and OS for mode, mtime, atime, birth time,
  uid/gid, link type, and file flags
- Add `--preserve` / `--no-preserve` controls with named groups rather than one
  platform-dependent switch
- Directory metadata is applied after children so child creation does not alter
  final directory timestamps or permissions
- Privileged ownership failures follow a documented strict/portable policy
- Nanosecond timestamp precision is preserved where format and platform allow
- Round-trip tests compare the full documented metadata contract

### A9 — Extended attributes and ACLs · P1 · L · Done (2026-08-30)

**As a** user archiving application data or user homes  
**I want** xattrs and ACLs preserved  
**so that** security labels and application metadata survive restoration.

Acceptance:

- POSIX ACLs, Linux xattrs, and macOS extended attributes/resource forks have a
  documented representation and compatibility behavior
- Creation records supported metadata by default; extraction allows opting out
- Unsupported metadata never disappears silently: warn+exit 2 or fail under
  `--strict-metadata`
- Security-sensitive attributes are restored only under an explicit safe policy
- Interop tests cover at least GNU/bsdtar conventions where applicable

Depends: A8.

**Implementation (2026-08-30).** Tar is the format that preserves extended
metadata. Create records it by default as GNU/star/libarchive PAX fields:
`SCHILY.xattr.<name>` with the raw value, `SCHILY.acl.access` /
`SCHILY.acl.default` for POSIX draft ACL text, and `SCHILY.acl.ace` for Darwin
ACL text. Extraction also reads `LIBARCHIVE.xattr.*` (percent-encoded name,
base64 value). POSIX ACLs are stored as SCHILY text rather than as
`system.posix_acl_*` xattrs so GNU tar and bsdtar see a single representation.
macOS resource forks are the `com.apple.ResourceFork` xattr.

`--preserve` / `--no-preserve` gained groups `xattrs`, `acls`, and `security`.
Default extract policy is `mode,times,xattrs,acls`; ownership and security stay
opt-in. `--preserve all` still does not enable `security`. `--strict-metadata`
fails create or extract when supported metadata cannot be stored or applied
(exit 1). ZIP, 7z, and raw streams have no portable xattr/ACL representation:
portable attributes produce a per-path warning and exit 2; `--strict-metadata`
refuses the operation. Security labels omitted from those formats are not
warned per file — tar is the format that keeps them.

Attribute classes:

| Class | Examples | Create (tar) | Extract default |
|---|---|---|---|
| Portable | `user.*`, most `com.apple.*`, resource forks | stored | restored |
| ACL | POSIX access/default; Darwin ACL | stored as SCHILY ACL | restored (`--no-preserve acls` opts out) |
| Security | `security.*`, `trusted.*` | stored | restored only with `--preserve security` |
| Internal | `com.apple.decmpfs`, `com.apple.provenance`, `com.apple.rootless` | never stored | n/a |

Tar extract no longer uses the tar crate's implicit xattr unpack, so security
labels cannot be applied before policy runs. File, directory, symlink, and hard
link members are materialized by xc; symlink mode/times/ownership use no-follow
primitives so a link cannot chmod its target. Directory xattrs and ACLs still
apply after children, on the final path.

Tests (`tests/xattr.rs` plus policy unit tests): xc tar round-trip, `--no-preserve
xattrs`, ZIP warn+exit 2 and `--strict-metadata` failure, bsdtar PAX interop,
macOS resource forks, and GNU tar interop when the local `gtar` is built with
xattr support. Linux POSIX ACL round-trip via `setfacl`/`getfacl` is gated on
Linux and skipped if those tools are absent.

Known limits: Homebrew `gtar` on this machine accepts `--xattrs` but is built
without xattr support, so that interop path is skipped rather than failed.
Darwin ACLs are xc-to-xc using native `acl_to_text` in `SCHILY.acl.ace`, not
libarchive's compact NFS4 form. Windows has no xattr/ACL restore; archives that
contain them warn or fail under `--strict-metadata`. APFS provenance and
transparent compression are deliberately out of the contract so everyday ZIP
creates on macOS are not exit-2.

### A10 — Sparse-file preservation · P1 · L · Done (2026-08-30)

**As a** user archiving VM images, databases, or disk images  
**I want** holes to remain holes  
**so that** archive creation and restore do not inflate disk usage.

Acceptance:

- Detect sparse extents without reading holes when the OS exposes them
- Tar creation uses a documented sparse representation with a portable fallback
- Extraction recreates holes and rejects impossible extent maps
- Logical and allocated sizes are visible in verbose list output
- Tests cover leading, middle, trailing, all-hole, and >4 GiB sparse files

### A11 — Link fidelity across formats · P1 · M · Done (2026-08-30)

**As a** user archiving trees with hard links and symlinks  
**I want** link identity preserved where possible  
**so that** restored trees do not duplicate data or change behavior.

Acceptance:

- Tar hard-link identity and relative/absolute symlink targets round-trip
  according to the extraction safety policy
- Formats without a native link representation require an explicit policy:
  dereference, skip, or fail; no implicit format-dependent surprise
- Windows junctions and reparse points are classified and handled safely
- Broken symlinks archive without dereferencing; dereference cycles fail clearly
- Link metadata limitations are included in `xc info` (A16)

Delivered: tar hard links (including forward-referencing archives) and relative
symlink round-trips; `--links {fail,skip,dereference}` for ZIP hard links and
all 7z links; broken symlinks store as links; dereference cycles fail; and
Windows-style link targets are rejected by the shared safety policy. The
`xc info` limitation bullet is tracked with A16, which owns the command.

### A12 — Reproducible archive mode · P1 · M

**As a** release engineer  
**I want** a stable archive from the same logical input  
**so that** artifacts can be verified and cached.

Acceptance:

- `--reproducible` normalizes timestamps, owner/group, permissions policy, and
  format-specific nondeterministic headers
- Source ordering is byte-defined and consistent across supported platforms
- The mode documents which filesystem distinctions cannot be reproduced across
  platforms
- Identical logical trees produce identical bytes for each supported format on
  the same target; cross-target expectations are tested and documented

---

## E3 — Everyday archive workflows

### A13 — Selective list, test, and extraction · P1 · M · Done (2026-08-30)

**As a** user restoring a few paths  
**I want** include patterns and exact member selection  
**so that** I do not need to unpack the entire archive.

Acceptance:

- `--include`, `--exclude`, and exact `--member` selection share one documented
  precedence model across list, test, and extract
- `--members-from FILE` supports newline and NUL-delimited names
- Matching operates on normalized archive paths before `--strip-components`;
  this order is explicit and tested
- A requested member that does not exist is distinguishable from a member that
  was excluded or unsafe
- Selection does not weaken whole-archive structural validation

**Implementation (2026-08-30).** Added shared `--include`, `--member`, and
`--members-from FILE` selection for tar, ZIP, and 7z list/test/extract flows;
`--null` selects NUL-delimited member files. Exclusion wins over positive
selectors, matching uses normalized pre-strip archive paths, and exact misses
are distinct from existing members excluded by policy. Every operation still
validates the complete archive member set, path safety, link targets, and
collision plan before selected output is listed, tested, or materialized.

### A14 — stdin/stdout and pipeline-safe operation · P1 · L · Done (2026-08-30)

**As a** user scripting archive operations  
**I want** `-` to mean stdin or stdout where unambiguous  
**so that** `xc` composes with SSH, object stores, and Unix pipelines.

Acceptance:

- Create can stream compatible formats to stdout; extract/list/test can read
  from stdin with `--format` when sniffing cannot decide
- Archive bytes are the only stdout content; diagnostics and progress use stderr
- Seek-requiring formats either spool within A5 limits or reject the operation
  before consuming input
- Broken pipes produce the conventional non-success result without a panic or
  misleading corruption message
- Atomicity limitations for streamed output are stated before work begins

**Implementation (2026-08-30).** Added `-` stdin/stdout handling for tar and
raw zstd/gzip/xz streams, explicit `--format` values for ambiguous input, and
bounded spooling for seekable ZIP/7z stdin. Streamed output keeps stdout
archive-only and sends diagnostics to stderr; seek-requiring stdout creates are
rejected before source reads, and the non-atomic streamed-output limitation is
documented.

### A15 — Large and generated input lists · P1 · M · Done (2026-08-30)

**As a** user archiving millions of paths  
**I want** file-list input that does not overflow argv  
**so that** automation can select sources precisely.

Acceptance:

- `--files-from FILE`, `--null`, and `--verbatim-files-from` support arbitrary
  platform-valid names without lossy UTF-8 conversion
- `--files-from -` composes with stdin unless stdin is already the archive data
- Relative names have an explicit base directory and interact predictably with
  `-C`, excludes, and duplicate sources
- Duplicate archive member names are rejected or resolved by a stated policy
- Million-entry input is processed with bounded memory or a documented spool

**Implementation (2026-08-30).** Added byte-preserving, record-at-a-time
`--files-from FILE` parsing with `--null` and `--verbatim-files-from`, including
`--files-from -` for generated source lists on stdin. File-list sources combine
with positional sources, are resolved after the global `-C` change, and remain
compatible with excludes. Duplicate archive member names are rejected after
walking and sorting the selected source set, before any archive is committed.
The parser does not load the list file itself into a byte buffer; the existing
archive walk materializes the expanded source entries as its documented spool
for large input sets.

### A16 — Rich archive inspection · P1 · M · Done (2026-08-30)

**As a** user deciding whether and how to restore  
**I want** a trustworthy summary of the archive  
**so that** I can see format, contents, sizes, and risks before writing.

Acceptance:

- `xc info ARCHIVE` reports detected format, compression/encryption, member and
  size totals, timestamps, link/special-file counts, and validation warnings
- `xc list --format {names,long,json}` has a versioned JSON schema
- Long output includes stored path, type, logical size, compressed size when
  known, mode, owner IDs, mtime, and link target
- Inspection identifies path collisions, unsupported metadata, encryption, and
  resource-limit estimates without extracting
- Machine output is stdout-only and diagnostics remain on stderr

**Implementation (2026-08-30).** Added native `info ARCHIVE` inspection with
validated member/type/size totals, compressed-size reporting when available,
mtime ranges, link and special-file counts, encryption flags where the format
exposes them, and explicit portability/resource warnings. Added `list` output
contracts for names, metadata-rich long rows, and versioned `xc.list.v1` JSON;
all inspection paths run the same structural safety validation before emitting
machine-readable output.

### A17 — Dry-run parity · P1 · S · Done (2026-08-30)

**As a** cautious user  
**I want** dry-run to exercise the real planner  
**so that** its answer matches what the next command would do.

Acceptance:

- Create dry-run walks sources and reports included, excluded, unreadable, and
  colliding entries without reading payload bytes
- Extract dry-run parses and validates the entire archive and reports conflict
  policy decisions without materializing entries
- JSON dry-run output is stable enough for automation
- Unsupported operations fail in dry-run exactly as they do in execution

**Implementation (2026-08-30).** Dry-run now walks create sources, counts
included/excluded/skipped entries, reports planned members, and performs full
archive validation for extract/list/test without materializing output. The
`--json` variant emits the versioned `xc.dry-run.v1` plan schema, while the
same planner rejects unsupported operations before execution.

Depends: A1, A3, A13, A16.

### A18 — Consistent prompts, diagnostics, and exit status · P1 · S · Done (2026-08-30)

**As a** human or script author  
**I want** predictable messages and status codes  
**so that** I can respond correctly without parsing prose.

Acceptance:

- One diagnostic vocabulary covers skipped, conflict, unsupported, unsafe,
  corrupt, interrupted, and I/O outcomes
- Exit 0 means complete success, exit 2 means an explicitly permitted partial
  result, and no fatal path can be downgraded to exit 2
- Prompts require a TTY and default to no; `--yes` is scoped and documented
- `--quiet` never hides errors; verbosity changes detail, not semantics
- Errors include the archive/member/source involved and a concrete remediation
  when one exists

**Implementation (2026-08-30).** Standardized the documented exit mapping for
complete, permitted-partial, I/O, and corrupt/unsafe outcomes; diagnostics stay
on stderr and retain the relevant path/member context. Quiet mode suppresses
only progress and warnings. Source removal remains TTY-gated with a default-no
prompt, while non-interactive callers must explicitly provide `--force`.

---

## E4 — Format coverage and protected archives

### A19 — ZIP read/write support · P1 · L

**As a** user exchanging archives with desktop and web tools  
**I want** first-class ZIP support  
**so that** the most common interchange format does not require another CLI.

Acceptance:

- Create, extract, list, test, selection, conflict policy, and dry-run work for
  `.zip`
- Support stored and deflate methods first; unsupported methods are identified,
  not reported as generic corruption
- ZIP64 is automatic when required and covered by boundary tests
- Filename encoding, timestamps, Unix modes, directories, and symlink policy are
  documented and interoperable with two independent tools
- All A1–A6 safety properties apply to ZIP before it is considered complete

**Done (2026-08-30).** ZIP create/extract/list/test, member selection, dry-run,
conflict policy, transactional staging, and archive-member safety validation are
implemented. Stored and deflate members are supported; unsupported ZIP features
now produce an explicit unsupported-feature diagnostic instead of being folded
into corruption. ZIP64-capable writing, UTF-8 names, timestamps, Unix modes,
directories, and the documented symlink/hard-link policy are covered by the ZIP,
selection, dry-run, and link interoperability tests.

### A20 — tar+bzip2 support · P1 · M

**As a** user opening established Unix archives  
**I want** `.tar.bz2`/`.tbz2` and raw `.bz2` support  
**so that** common historical archives work without shelling out.

Acceptance:

- Extension inference, magic detection, create, extract, list, and test match
  the existing gzip/xz experience
- Compression levels are validated according to bzip2 semantics
- Archives interoperate in both directions with a system bzip2/tar toolchain
- Concatenated streams and trailing-data policy are documented and tested

**Done (2026-08-30).** Native bzip2 streaming now supports `.tar.bz2`, `.tbz2`,
`.tbz`, raw `.bz2`, and magic-byte inference for create/extract/list/test. Levels
are clamped to bzip2's 1–9 range with a warning, system `bzip2`/`tar`
interoperability is tested in both directions, concatenated bzip2 members are
accepted, and non-bzip2 trailing bytes are rejected as corrupt (exit 4).

### A21 — Encrypted archive workflow · P1 · L

**As a** user storing sensitive archives  
**I want** password-protected 7z and ZIP archives  
**so that** encryption is available without leaking secrets through argv.

Acceptance:

- `--password-file`, environment/file-descriptor input, and TTY prompt are
  supported; a literal password flag is rejected or loudly discouraged
- Creation uses authenticated modern encryption offered by the format; weak
  legacy ZIP crypto is read-only and explicitly labeled weak
- 7z header encryption can hide member names; list/test/extract prompt only when
  needed
- Wrong/missing passwords have a distinct diagnostic and never produce partial
  plaintext output under transactional extraction
- Secrets are redacted from dry-run, logs, process diagnostics, and reports and
  are zeroized where practical

Depends: A19 for ZIP; may ship first for 7z.

**Done (2026-08-30).** Password material can be supplied by file, environment
variable, inherited file descriptor, or an explicit no-echo TTY prompt without
ever accepting a literal password value in argv. 7z creation uses the native
AES-256-SHA-256 method and encrypted headers; list/test/extract accept the same
sources, keep transactional extraction, and distinguish missing from invalid
passwords. ZIP creation remains intentionally unencrypted, while read-side
legacy ZIP crypto is supported and documented as weak/read-only.

### A22 — Optional read-only compatibility formats · P2 · L

**As a** user receiving archives from other ecosystems  
**I want** safe read-only support for selected additional formats  
**so that** `xc` can inspect and restore them without pretending it can create
them faithfully.

Candidate order: RAR (including multi-volume), tar.lz4, tar.br, then platform
formats justified by real demand.

Acceptance:

- Each format has an explicit capability row: list/test/extract/create,
  encryption, links, metadata, and multi-volume
- Proprietary formats use legally redistributable implementations and are never
  silently delegated to an ambient binary
- A format does not ship until A1–A6 and interoperability fixtures pass
- Unsupported features identify the feature and member rather than saying only
  “corrupt archive”

**Done (2026-08-30).** Added a bundled, read-only LZ4-frame path for
`.tar.lz4`/`.tlz4` and raw `.lz4`, including extension and magic inference,
list/test/extract interoperability with system `tar` and `lz4`, and an explicit
creation rejection. The README now carries the capability matrix; RAR and
Brotli remain explicitly unsupported rather than being delegated to ambient
tools.

**RAR added 2026-09-02**, the candidate this story named first. Read-only:
list, check, info and extract, with creation refused because the algorithm is
proprietary and no implementation may exist. Verified against RARLAB's own
`unrar 7.23` — identical listings and byte-identical extracted trees.

Against this story's own acceptance:

- ~~An explicit capability row~~ done; the README matrix now carries `rar`.
- ~~Legally redistributable implementation, never delegated to an ambient
  binary~~ done. The UnRAR C sources are vendored through `unrar-ng` and
  compiled in; nothing shells out. They are redistributable but not open
  source, so they sit behind a **default-on `rar` feature** — a packager who
  cannot ship non-free code builds `--no-default-features` and still gets a
  binary that *recognizes* a RAR and says it cannot read it. The licence's
  clause 2 requires reproducing its text; THIRD-PARTY-LICENSES.md does.
- ~~Unsupported features identify the feature and member~~ done for creation
  and for a feature-less build. **One gap is documented rather than closed:**
  `check` catches damaged headers and CRC mismatches, but a RAR truncated
  before a header boundary is reported by `RARReadHeaderEx` as a clean end of
  archive, so it lists as empty and passes. RARLAB's `unrar` distinguishes it;
  the library API does not expose the difference. Pinned by
  `rar_corruption_is_caught_but_truncation_is_not` so a crate version that
  starts exposing it fails the test and gets fixed.

Member bytes are pulled out with `read()` and written through xc's own
`sanitize`/`TreeTarget` path rather than by UnRAR, so RAR restores get the same
staged commit and the same refusal of escaping paths as tar — tested.

### A23 — Multi-volume archives · P2 · L

**As a** user moving large archives across size-limited media  
**I want** split creation and restore  
**so that** I can use `xc` without manual split/join steps.

Acceptance:

- `--volume-size` produces deterministically named parts without overwriting
- List/test/extract discover the complete set from any selected part and detect
  missing, duplicated, reordered, or corrupt parts before commit
- Partial creation cleans up all newly created parts
- Encryption and integrity cover the set, not merely individual fragments

**Done (2026-08-30).** `--volume-size` now creates deterministic zero-padded
`.001`, `.002`, … parts after a successful archive build, refuses pre-existing
parts, cleans up newly created parts on split failure, and removes the completed
base file only after publication. Opening any part discovers and validates a
contiguous set before normal archive processing; reassembly preserves archive
checksums and encrypted 7z integrity, while extraction remains transactional.

---

## E5 — Archive mutation and integrity

### A24 — Embedded integrity manifest · P1 · M

**As a** user keeping archives long term  
**I want** optional content and metadata hashes  
**so that** `xc -t` verifies more than successful decompression.

Acceptance:

- `--manifest` stores a versioned manifest with a modern content hash per regular
  file plus the metadata fields included in verification
- The manifest has a reserved collision-safe location and cannot be confused
  with a user file
- `-t` reports missing, extra, mismatched, and unreadable members and supports
  versioned machine output
- Verification remains streaming where possible and bounded by A5
- Unsigned hashes are described as integrity checks, not proof of authorship

**Done (2026-08-30).** `--manifest` now embeds the versioned
`.xc/manifest.v1` JSON document in tar, ZIP, and 7z archives. It records
SHA-256, size, and available mode/mtime metadata for each regular file;
`xc -t` verifies the complete archive independent of member selection and
reports missing, extra, unreadable, and mismatched members. Manifest parsing
is bounded to 64 MiB, and `-t --json` emits the versioned
`xc.manifest.verify.v1` result with separate content-hash and signature
statuses. The reserved `.xc/` namespace prevents source collisions, and the
documentation explicitly distinguishes unsigned integrity checks from
authorship proof.

### A25 — Signed manifests · P2 · M

**As a** publisher or recipient  
**I want** to sign and verify an archive manifest  
**so that** tampering and source identity can be checked independently of the
transport.

Acceptance:

- Signing uses an established external key format/protocol rather than a custom
  cryptosystem
- Verification can be required before extraction commits
- Trust/key lookup is explicit and non-interactive use is documented
- Signature status is distinct from content-hash and codec-checksum status

Depends: A24.

**Done (2026-08-30).** Signed manifests use the established Minisign format
and are stored as the reserved `.xc/manifest.v1.minisig` member. Creation uses
`--manifest-signing-key` with an unencrypted Minisign secret key; testing and
extraction accept an explicit `--manifest-public-key`, while
`--require-signature` fails closed before extraction commits. Signature
verification is separate from content-hash verification and codec checks, and
key loading is documented as explicit and non-interactive.

### A26 — Atomic add, replace, and delete · P2 · L

**As a** user maintaining a long-lived archive  
**I want** to change members without manually extracting and recreating it  
**so that** routine archive maintenance is one safe operation.

Acceptance:

- `xc update`, `xc delete`, and `xc rename` use the same member-selection and
  conflict vocabulary as extraction
- Immutable/solid formats are rewritten through a sibling temporary archive and
  atomically replaced; no claim of in-place efficiency is made
- Original format settings and unsupported metadata are preserved or the
  operation refuses before writing
- Failure leaves the original archive byte-for-byte unchanged
- `--dry-run` prints the member-level change plan

Depends: A3, A13, A17, A24.

---

## E6 — Backup workflows and recovery operations

Implementation note (2026-08-30): the current implementation pass covers the
named-record, snapshot/hook, incremental-chain, retention/locking,
catalog/verification/drill, explicit remote push/reconciliation, and the
versioned content-addressed store surfaces (A33–A40 core paths), with focused
and full all-target tests passing. Ordinary backup records remain interoperable
archives; deduplication is opt-in. A40 stores support verified loose objects,
deduplicated pack compaction, authenticated AES-256-GCM objects, and
transactional migration/key rotation; restore remains an explicit materializing
operation back to an ordinary backup destination.

### A33 — Named backups and immutable backup records · P1 · M

**As a** user protecting a workstation or project  
**I want** a first-class backup command with descriptive, immutable records  
**so that** I can identify a recovery point without inventing fragile tar-file names.

Acceptance:

- xc backup SOURCE... DEST creates a timestamped, collision-resistant backup
  record with label, host, source-root, format, and tool-version metadata
- The default record is a complete archive; the command never silently treats
  a partial or mutation-detected create as a backup point
- A machine-readable backup descriptor is written atomically beside the archive
  and includes archive hash, manifest status, byte count, and creation result
- Source roots are restored beneath stable recorded names rather than depending
  on the caller's current directory; explicit path remapping is supported
- Backup profiles may live in a config file, but secrets, passwords, and shell
  command text are never copied into archive metadata or status output

Depends: A7, A18, A24.

### A34 — Consistent live-source capture · P1 · L

**As a** user backing up active files, virtual machines, or databases  
**I want** a stated consistency boundary  
**so that** a backup is not merely a collection of individually readable files.

Acceptance:

- --snapshot=auto|required|off selects a supported filesystem snapshot when
  available; required refuses rather than falling back to a live walk
- Native backends are capability-gated and documented (APFS, Btrfs, VSS, or
  other supported platforms); snapshot cleanup runs on success, failure, and
  interruption
- --pre-hook and --post-hook use argv arrays or config arrays, never an
  implicit shell; their exit status and bounded output are recorded in the
  backup descriptor
- Hooks can coordinate database dump/flush/freeze operations, but the user
  must explicitly opt into any command that can mutate a source
- Without a snapshot, A7's mutation detection remains active and the descriptor
  says the backup was a live-filesystem capture

Depends: A7, A27, A29.

### A35 — Incremental backups with validated chains · P1 · L

**As a** user with recurring backups  
**I want** incrementals based on a known full backup  
**so that** routine backups are smaller without sacrificing restore certainty.

Acceptance:

- xc backup --incremental BASE records additions, modifications, metadata
  changes, renames where reliably detectable, and deletions since a validated
  parent descriptor
- Each incremental names and hashes its exact parent; creation refuses a missing,
  corrupt, incompatible, or partial parent
- Change detection has a documented identity/mtime/size algorithm and can
  request full-content hashing for ambiguous files
- xc restore BACKUP resolves and validates the full chain before changing the
  destination; a chain with a missing or mismatched member fails closed
- --full forces a new independent recovery point, and a test fixture proves
  full-plus-incremental restoration matches the final source tree

Depends: A8, A24, A33.

### A36 — Retention, pruning, and backup-set locking · P1 · M

**As a** user with limited storage  
**I want** safe retention rules  
**so that** old backups are removed without deleting the last usable recovery point.

Acceptance:

- xc backup prune supports explicit keep-last, daily, weekly, monthly, age,
  label, and dry-run policies
- Pruning recognizes only backup records created by xc and refuses arbitrary
  paths, malformed descriptors, incomplete sets, and records outside the
  selected backup root
- Parent/child dependencies are resolved before deletion; a full backup is not
  removed while a retained incremental depends on it
- A per-backup-root lock prevents create, verify, restore, and prune from racing;
  stale-lock recovery requires explicit confirmation and records an audit event
- Deletion failures leave descriptors and archives consistent enough for a later
  retry; no partially pruned chain is reported as healthy

Depends: A33, A35, A29.

### A37 — Backup catalog, search, and restore-point selection · P1 · M

**As a** user recovering one file under pressure  
**I want** to discover which backup contains it  
**so that** I do not manually inspect every archive.

Acceptance:

- xc backup list and xc backup find PATH read descriptors and manifests to show
  timestamp, label, source roots, parent chain, verification state, and
  matching members
- Human output is concise; --json emits a versioned schema suitable for
  scripts and UI clients
- Catalog rebuilding is deterministic from backup descriptors, so a lost index
  is recoverable and is never the sole source of truth
- Selecting a restore point can preview the exact chain, target paths, conflicts,
  and metadata policy before restore begins
- Search distinguishes an absent path from a path deleted by a later incremental
  and from a backup whose manifest cannot be trusted

Depends: A13, A24, A33, A35.

### A38 — Verification schedules and restore drills · P1 · M

**As a** user relying on backups during an outage  
**I want** evidence that backups can actually be restored  
**so that** I find corruption or an unusable chain before an emergency.

Acceptance:

- xc backup verify checks archive decoding, manifests, descriptor hashes, and
  every dependency in an incremental chain without materializing a restore
- xc backup drill restores a chosen recovery point into an isolated temporary
  destination and compares the documented metadata and manifest contract
- Verification/drill status is stored as an append-only, machine-readable
  result record; a failed run never overwrites the last successful result
- Sampling modes are explicit and never described as a full restore test;
  full-drill resource requirements and cleanup behavior are documented
- Exit status distinguishes healthy, incomplete/partial, corrupt, unavailable,
  and policy-blocked backup sets

Depends: A2, A8, A24, A35.

### A39 — Remote backup destinations and resumable transfer · P1 · L

**As a** user keeping an off-machine copy  
**I want** a secure remote backup destination  
**so that** hardware loss does not also lose every recovery point.

Acceptance:

- Remote destinations use an explicit transport abstraction with secure,
  non-interactive credential handling; xc never builds an unquoted shell command
  from a destination string
- Initial upload, resume, and retry verify bytes and descriptor hashes before a
  remote backup record becomes visible
- Upload is staged to a temporary remote object/path and committed atomically
  when the destination supports it; weaker backends expose their guarantee
- Local and remote inventory reconciliation identifies missing archives,
  descriptors, or divergent hashes without deleting either copy automatically
- Network interruption, credential failure, and remote quota errors preserve a
  recoverable local record and provide an actionable retry state

Depends: A14, A21, A24, A33, A29.

### A40 — Content-addressed storage and deduplicated backup packs · P2 · L

**As a** user with many similar backup points  
**I want** optional deduplication  
**so that** retention does not multiply storage for unchanged content.

Acceptance:

- Deduplication is an explicit backup-store format, separate from ordinary tar
  compatibility archives, with versioned chunking and object identifiers
- Every restore validates object hashes and reports missing/corrupt chunks before
  committing output
- Garbage collection is reference-safe across retained backup records and runs
  under the same lock as A36
- Pack migration, compaction, and key rotation are transactional and leave the
  prior store readable until the new one verifies
- Documentation makes the interoperability and recovery trade-off clear: a
  deduplicated store is not a standalone tar file

Depends: A24, A35, A36, A39.

---

## E7 — Portability, quality, and release readiness

### A27 — Cross-platform filesystem behavior · P0 · L

**As a** Linux, macOS, or Windows user  
**I want** the same safety contract on my platform  
**so that** archive behavior does not depend on where it was built.

Acceptance:

- CI runs unit and integration tests on current Linux, macOS, and Windows
- Path handling covers non-UTF-8 Unix names, non-BMP Windows names, separators,
  drive/UNC roots, reserved names, trailing dots/spaces, and case folding
- Platform-specific metadata and link behavior are documented and tested
- Archives created on each OS are exercised on the other two via committed
  fixtures or a fixture-generation matrix
- Unsupported guarantees are compile-time/platform-visible, not silent

### A28 — Property, fuzz, and hostile-fixture coverage · P0 · L

**As a** maintainer  
**I want** automated tests beyond happy-path fixtures  
**so that** parser and filesystem edge cases fail closed.

Acceptance:

- Property tests generate trees containing empty/large files, deep paths,
  Unicode and platform-valid odd names, links, permission modes, and mutations
- Fuzz targets cover magic detection, nested decoding, tar/7z/ZIP metadata,
  path sanitization, member planning, and CLI normalization
- A hostile corpus includes traversal, collisions, link chains, malformed
  headers, truncation at every structural boundary, bombs, and wrong passwords
- Every discovered crash or escape becomes a permanent regression fixture
- CI has a bounded smoke fuzz run; longer fuzzing is scheduled separately

### A29 — End-to-end recovery matrix · P0 · M

**As a** maintainer  
**I want** failures injected across every write path  
**so that** atomicity claims are continuously proven.

Acceptance:

- Fault injection covers read, decode, encode, temp-file, fsync, rename, metadata,
  out-of-space, permission, and signal failures
- Tests assert destination/original preservation and absence of leaked temporary
  artifacts
- Create, raw extract, tree extract, encrypted extract, and archive mutation are
  covered as those capabilities land
- Recovery behavior is included in the public compatibility contract

Depends: A2, A7.

### A30 — Interoperability and conformance matrix · P1 · M

**As a** user exchanging archives  
**I want** documented compatibility evidence  
**so that** I know which format features survive other tools.

Acceptance:

- A checked-in matrix lists read/write results, metadata fidelity, encryption,
  large-file boundaries, and known limitations by format
- Every writable format is read by at least two independent implementations;
  xc reads representative archives from both
- Fixtures record producer and version and avoid relying only on binaries present
  on the developer machine
- Compatibility regressions block release unless explicitly documented

### A31 — Installable, auditable releases · P1 · M

**As a** user  
**I want** verified binaries and normal package-manager installation  
**so that** I can use `xc` without cloning the repository.

Acceptance:

- Release artifacts exist for supported Linux, macOS, and Windows targets
- Artifacts include checksums, signatures/provenance, license notices, shell
  completions, and man pages
- At least one native package path per OS is documented; `cargo install` remains
  supported
- Dependency license and vulnerability checks run in release CI, including
  vendored patches and native codec code
- Version output identifies the xc version and enabled format capabilities

### A32 — Task-oriented documentation · P1 · M

**As a** new user  
**I want** restore-first documentation with copyable recipes  
**so that** I can use dangerous options correctly without learning internals.

Acceptance:

- Quick start covers create, inspect, test, full restore, selective restore,
  conflicts, encryption, stdin/stdout, and recovery after interruption
- A format/capability table states metadata, links, encryption, streaming,
  mutation, and portability limitations
- A safety guide explains transactional extraction, resource limits, untrusted
  archives, overwrite policies, and exit codes
- Every flag appears in generated reference documentation and has at least one
  validation test
- Migration notes explain intentional changes from v1 defaults, especially
  extraction overwrite and partial-create behavior

---

## Delivery slices

### UX track — Make xc the command people remember

A41, A42, A43, and A45 establish the task vocabulary, inferred destinations,
profiles, and recovery path early. A44 lands once the shared plan and diagnostic
contracts exist. A46 and A47 ship with the documentation, packages, and
interoperability evidence.

This track runs through every numbered slice rather than waiting for a final
polish phase. No slice is complete if its new capability is available only
through expert format flags or if its failure path does not teach the canonical
next command.

### Slice 1 — Make existing operations trustworthy

A41, A43, A1, A7, A6, A18, then A2 and A29.

After this slice, create cannot report false completeness, extraction does not
overwrite implicitly, failures have a recovery story, and the common command
and profile vocabulary is established before more features inherit the surface.

### Slice 2 — Close the untrusted-archive boundary

A3, A5, A4, A28.

After this slice, path validation, filesystem writes, resource consumption, and
hostile inputs share one tested threat model.

### Slice 3 — Define and preserve the filesystem contract

A8, A27, A11, A9, A10, A12.

This slice makes “round trip” precise across platforms instead of treating file
contents alone as success.

### Slice 4 — Complete normal CLI workflows

A13, A16, A17, A42, A15, A14, A24, A44, and A45.

This delivers selective restore, useful inspection, reliable dry-run, large
input sets, pipelines, durable verification, safe inferred destinations, and a
human feedback loop from preflight through error recovery or completion.

### Slice 5 — Complete the v2 format promise

A19, A20, A21, A30.

ZIP, bzip2, and protected archives are intentionally after the shared safety
and metadata layers so each new decoder inherits the same behavior.

### Slice 6 — Make xc a dependable backup tool

A33, A34, A35, A36, A37, A38, and A39.

This turns a set of archives into recoverable backup history: consistent
capture, explicit recovery points, incremental chains, retention, off-machine
copies, and routine restore evidence.

### Slice 7 — Ship v2

A31, A32, A46, and A47, then complete the P0/P1 release-gate audit. The audit
includes the first-use task completion gate, not only feature and safety checks.

### Post-v2 depth

A22, A23, A25, A26, guided by actual user demand.

---

## Cross-cutting rules

- **One policy engine, every format.** Conflict handling, limits, member
  selection, path safety, metadata policy, and diagnostics must not be
  reimplemented independently by tar, 7z, ZIP, or raw paths.
- **Success means complete.** Skips are opt-in partial results; corruption,
  unsafe paths, source mutation, and failed verification are fatal.
- **Plan before write.** If an operation cannot describe its effects in dry-run,
  it is not ready to mutate the filesystem.
- **No lossy path round trips.** Display may be escaped or lossy; stored and
  restored platform-valid names may not be.
- **Formats expose capabilities.** Unsupported encryption, metadata, methods,
  or mutations are capability errors, not generic corruption.
- **Atomic claims are tested with faults.** Happy-path tests do not prove
  recovery behavior.
- **Secure defaults stay convenient.** Escape hatches such as `--in-place`,
  `--limits none`, `--allow-partial`, and special-file restore are explicit and
  visible in the resolved plan.
- **One obvious path for common jobs.** Pack, inspect, check, and unpack each
  have one canonical command that does not require choosing a codec or recalling
  tar flag order; expert controls extend that path instead of replacing it.
- **The interface explains its decisions.** Any inferred destination, profile,
  conflict policy, or compatibility trade-off is visible through the normal
  plan, receipt, help, and `--explain` vocabulary.
- **Ease of use is tested, not advertised.** Examples execute in CI, suggested
  remediation commands parse, and the first-use tasks in A47 are a release gate.
- **Benchmarking is maintenance-only here.** Performance checks may guard against
  accidental pathological behavior, but benchmark commands, charts, external
  comparisons, and tuning research remain in the benchmark backlog.

## Explicit non-goals

- Incremental/deduplicating backups, snapshots, retention policies, and catalog
  databases; those define a backup product rather than an archiver
- Remote storage, synchronization, cloud credentials, and transfer scheduling
- A GUI or filesystem mount interface
- Full GNU/BSD tar command-line emulation; xc teaches a smaller task-oriented
  interface while preserving archive interoperability
- Proprietary RAR creation
- Codec benchmark expansion or “fastest archiver” positioning
