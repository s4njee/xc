# xc — Windows backlog: `tar.zst` on a platform xc has never been compiled for

Stories that answer one question, asked by someone on Windows who has just
been handed a `.tar.zst` by a colleague on Linux:

> **Does `xc` work here, and can I trust what it gives me back?**

Today the honest answer is "nobody knows." `xc` has never been built for a
Windows target, never been tested on one, and is not shipped for one. That is
not the same as saying it is Unix-only: the tree carries 44 `cfg(windows)` /
`cfg(not(unix))` branches across 22 files, and `src/archive/sanitize.rs`
rejects UNC paths, drive prefixes and reserved device names *on every
platform*. Someone has been writing for Windows all along. None of it has ever
been compiled.

This backlog is about closing that gap for the format that matters most —
**`tar.zst`**, the default `xc pack` output — and being explicit about what
Windows cannot do rather than discovering it mid-restore. The terminal
experience from [backlogv3.md](backlogv3.md), the safety contracts from
[backlogv2.md](backlogv2.md), and the performance work in
[SHIP-BACKLOG.md](SHIP-BACKLOG.md) all assume a POSIX filesystem and a POSIX
terminal. Where they do, this backlog says so and names the Windows spelling.

It subsumes and supersedes A27 in backlogv2 ("Cross-platform filesystem
behavior · P0 · L"), which stated the goal in six bullets and was never
started.

## Starting point (as of 2026-09-05)

Line references are against the working tree of branch `u1-progress` on
2026-09-05, which is **mid-port and moving** — see *Work already in flight*
below. Where a number has drifted, the named function is the anchor.

### There is no Windows lane, and you cannot make one from a Mac

[.github/workflows/ci.yml:18](.github/workflows/ci.yml) is the whole matrix:

```yaml
os: [ubuntu-latest, macos-latest]
```

`cargo check --target x86_64-pc-windows-msvc` was attempted on this checkout.
It does not reach `rustc` at all — the vendored C stops it first:

| build | first failure |
| --- | --- |
| default features | `unrar-ng-sys` compiling `vendor/unrar/*.cpp`: `fatal error: 'new' file not found` |
| `--no-default-features` | `zstd-sys` compiling libzstd: `threading.h:39: fatal error: 'windows.h' file not found` |

So **the number of Rust-level errors on Windows is currently unknown**, and
cannot be discovered from a developer machine without an MSVC header set. That
is the single fact that orders this backlog: every other story is unverifiable
until a runner exists that can compile the tree. `cargo build` comes before
`cargo test`, and both come before any behavioural claim.

### The tree is not naive about Windows — it is untested about Windows

Already written, never executed:

- `src/archive/sanitize.rs:128-146` folds `\` to `/`, rejects `//` (UNC) and
  `C:` drive prefixes, and rejects CON/PRN/AUX/NUL/COM1-9/LPT1-9/CLOCK$ per
  component — with the extension stripped and trailing dots and spaces trimmed
  before the comparison. This runs on Linux and macOS today.
- `src/archive/sanitize.rs:72-83` `portable_collision_key` folds case and
  normalizes NFC, so `README` and `Readme` in one archive is refused
  everywhere — the NTFS/APFS hazard, defended pre-emptively.
- `src/archive/mod.rs:926-929` `commit_temp` has a `#[cfg(windows)]`
  `remove_file` before `fs::rename`, because Windows will not rename over an
  existing file.
- `src/links.rs:184-217` `create_link` tries `symlink_file` then `symlink_dir`
  and returns an error naming Developer Mode.
- `src/shell.rs:125-141` `quote_windows` exists.
- `src/archive/zip.rs:488-495` extracts ZIP symlinks with `symlink_file`.
- `src/format.rs:78` lowercases before matching extensions, so `FILE.TAR.ZST`
  is detected — the correct direction for a case-insensitive filesystem.

None of the above has been compiled by any CI or any developer. The
`#[cfg(windows)]` arms are, at time of writing, prose.

### Work already in flight

The working tree (branch `u1-progress`, uncommitted) is mid-port and has
already landed the first layer:

- `Cargo.toml` — `libc` and `xattr` moved out of unconditional
  `[dependencies]`/`[dev-dependencies]` into `[target.'cfg(unix)'.…]`, and a
  `[target.'cfg(windows)'.dependencies]` on `windows-sys` was added.
- `src/stats.rs` — `GetProcessTimes` implementation of `cpu_times()`, the
  Windows counterpart of `getrusage(RUSAGE_SELF)`. Peak RSS stays 0.
- `src/sparse.rs` — test module split into `#[cfg(all(test, unix))]` and a new
  `#[cfg(all(test, windows))] mod windows_tests` asserting every file reports
  dense.
- `src/links.rs` — hard-link identity on Windows deliberately reduced to
  `None`, because `number_of_links`/`file_index` are still unstable.
- `src/environment.rs` — `filesystem_type` restructured so the non-Unix arm
  does not fall through to a binding that was never created.

Stories below are written to sit on top of that, not to repeat it. **W1's first
job is to find out whether it is enough**, because none of it has been compiled
for Windows either.

### What a Windows user would hit, in order

Every row is a `#[cfg(not(unix))]` branch that exists and has a known
behaviour; none has been observed running.

| # | What happens | Where |
| --- | --- | --- |
| 1 | An ordinary Linux-made `tar.zst` carrying `SCHILY.xattr.*` prints one warning **per attribute per file** and exits **2** (`Outcome::Partial`) | `src/archive/attrs.rs:311-319`, defaults at `src/plan.rs:98-99` |
| 2 | File mode is silently discarded on restore — `let _ = policy;` | `src/archive/extract.rs:697-698` |
| 3 | `xc pack` writes **no hard-link headers at all**; every name carries a full copy | `src/archive/tar.rs:450-458`, `:615-616` |
| 4 | The progress bar never renders: `TERM` is unset on Windows, and unset is treated as dumb | `src/progress.rs:1083-1088` |
| 5 | Every confirmation prompt silently answers "no": `File::open("/dev/tty")` always fails | `src/prompt.rs:41` |
| 6 | The atomic no-replace leaf install (`linkat` without `AT_SYMLINK_FOLLOW`) degrades to `fs::rename`, which silently overwrites | `link_staged_leaf` / `move_staged_leaf`, src/archive/extract.rs:1992-2031 |
| 7 | Ctrl-C cannot delete a temp another thread still has open, and reports it removed anyway | `install_interrupt_handler` / `remove_temp_path`, src/archive/mod.rs:985-1061 |
| 8 | Symlink mtime restore is a no-op returning `Ok(())` | `src/archive/extract.rs:800-803` |
| 9 | `--password-fd` is a usage error | `src/password.rs:95` |
| 10 | Member names containing `< > : " \| ? *`, control bytes, or a trailing dot or space pass validation and fail at `File::create` mid-extraction | `src/archive/sanitize.rs:141-146` — the loop checks device names only |

### What must not regress

- `sanitize.rs`'s Windows rejections run on **all** platforms and are pinned by
  tests (`sanitize.rs:446-509`). Making Windows work must not turn them into
  `cfg(windows)`-only checks; a Linux box unpacking onto a mounted NTFS share
  needs them too.
- The `linkat`-based commit on Unix (backlogv2 A2/A4, SHIP-BACKLOG S4/S24) is
  both a safety property and a measured performance win. Windows gets its own
  implementation; it does not get to simplify Unix's.
- `xc` archives stay readable by `tar`. Nothing here changes the tar stream.

## What "Windows support" means

The gate is satisfied when a Windows user can say each of these truthfully:

1. **It builds and the tests run.** A Windows CI lane compiles `xc` with
   `-D warnings`, runs the suite, and the list of skipped tests is explicit and
   justified rather than incidental.
2. **A `tar.zst` from a colleague restores, and exits 0.** Ordinary Linux-made
   archives carrying xattrs, modes, and symlinks restore without a warning
   storm and without exit 2, and what could not be reproduced is summarised
   once, not once per file.
3. **Nothing lands under a name Windows cannot create.** Illegal characters,
   trailing dots and spaces, ADS-shaped names and over-long paths are refused
   before the first byte is written, by the same preflight that already
   refuses `..`.
4. **A restore is as safe here as on Linux.** The staged commit does not
   silently overwrite a destination that appeared while extraction ran, and
   Ctrl-C either removes the temp or says it did not.
5. **I could see it working.** The bar renders in Windows Terminal and in
   conhost, prompts can be answered, and suggested commands paste into
   PowerShell.
6. **I know what it does not do.** A COMPATIBILITY section states plainly that
   ownership, POSIX modes, xattrs, ACLs, sparse detection and hard-link folding
   are not reproduced on Windows, and why.

Priority is part of the story ID: **P0** is a defect a Windows user hits in the
first session, **P1** blocks the gate, **P2** is depth. Sizes are S / M / L.
IDs are stable; order is in *Delivery slices*.

---

## E0 — A lane that can tell you

Nothing else in this backlog is verifiable until the tree compiles somewhere
that is Windows. This epic buys the ability to be wrong out loud.

### W1 — A Windows CI lane that builds `xc` · P0 · M

**As a** maintainer
**I want** `windows-latest` in the CI matrix
**so that** every `cfg(windows)` branch is at least compiled before I claim it
works.

The blocker is native code, not Rust. On a `windows-latest` runner MSVC and the
Windows SDK are present, so `zstd-sys`, `liblzma-sys` and `unrar-ng-sys` should
build without cross-compilation — but that is a prediction, and the first job of
this story is to replace it with an observation. `bzip2` is already the pure-Rust
`libbz2-rs-sys` backend and costs nothing here.

Acceptance:

- `os: [ubuntu-latest, macos-latest, windows-latest]` in
  [ci.yml:18](.github/workflows/ci.yml), `fail-fast: false`
- `cargo build --release --all-targets` passes with `RUSTFLAGS: -D warnings`,
  and `cargo clippy --all-targets -- -D warnings` passes
- Every Rust-level compile error found is fixed with a *working* Windows
  branch, not a `todo!()` or a silently-wrong default; where a capability
  genuinely does not exist, the branch produces the documented degradation and
  the degradation is named in W18
- `src/links.rs:172` `is_reparse_point` has no callers and will fail
  `dead_code` under `-D warnings` — it is either wired into the extract-side
  junction classification it claims to serve, or deleted
- The `Generated docs are current` step (`git diff --exit-code -- docs/generated`)
  passes on Windows; add a `.gitattributes` pinning `docs/generated/**` to LF
  if checkout line-ending translation breaks it
- If `unrar-ng` cannot build on MSVC, the lane runs `--no-default-features` and
  W19 owns fixing it — the lane does not wait on RAR
- The lane is required, not advisory

The precedent for why this matters is already written down, in
SHIP-BACKLOG.md:1751-1760: "zero warnings" was true on macOS and false on Linux
because `EOPNOTSUPP` and `ENOTSUP` are the same number on one and different on
the other. *A single-platform gate is not a gate.* That was two platforms; this
is three.

### W2 — The test suite runs on Windows, and says what it skipped · P0 · M

**As a** maintainer
**I want** `cargo test` green on Windows with an explicit skip list
**so that** "passes on Windows" means something specific.

388 integration tests exist. Seven files are already `#![cfg(unix)]` at the
crate level (`links.rs`, `list_display.rs`, `preview.rs`, `prompt.rs`, `tty.rs`,
`sparse.rs`, `xattr.rs`) and will compile to nothing — which is honest for the
`forkpty` ones and a *coverage hole* for `links.rs`, whose subject matter is
exactly what Windows does differently.

Acceptance:

- `cargo test --release --no-fail-fast` is green on the Windows lane
- `tests/extract.rs:4` has a file-scope `use std::os::unix::fs::{…}` that is not
  gated; it and every peer like it are gated so the file's portable tests still
  run rather than the whole file vanishing
- Tests that shell out with **no skip guard** are given one or gated:
  `tests/documentation.rs:7` (`sh docs/examples.sh`, asserted success),
  `tests/matrix.rs:562,568,591,597,616` (`sh -c "tar cf - … | gzip"`, asserted
  success), `tests/create.rs:12,18,215` (`zstd`, `tar`)
- Tests that already skip when a tool is absent (`aunpack.rs`, `root_entry.rs`,
  `bzip2.rs`, `lz4.rs`, `zip.rs`) keep skipping, but the run **prints a summary
  of what was skipped and why** — a silent skip on a new platform is how a
  coverage hole becomes permanent
- A `docs/examples.ps1` or a portable Rust harness replaces the `sh`
  dependency for the documentation smoke test, or that test is explicitly
  Unix-only and W18 records that the examples are verified on Unix only
- The skip list is committed as a document, not discovered by reading cfg
  attributes

Depends: W1.

### W3 — Interrupt tests that mean something without SIGINT · P1 · M

**As a** maintainer
**I want** the Ctrl-C contract tested on Windows
**so that** W12's cleanup fix is pinned rather than asserted.

`tests/interrupt.rs` is 583 lines, 10 tests, zero cfg gates, and every one of
them goes through `raise_int()` at `tests/interrupt.rs:23-26`:

```rust
unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGINT) == 0 }
```

There is no Windows equivalent with these semantics.
`GenerateConsoleCtrlEvent(CTRL_C_EVENT, pid)` requires the child to share the
caller's console group; a `CREATE_NEW_PROCESS_GROUP` child has `CTRL_C_EVENT`
disabled and accepts only `CTRL_BREAK_EVENT`. Delivery is asynchronous on a new
thread, so the sub-millisecond commit window that
`a_second_ctrl_c_abandons_the_commit_and_says_so` (`interrupt.rs:338`) aims at
with a 200-signal burst does not translate.

Acceptance:

- `raise_int` becomes a cfg-split helper: `kill(SIGINT)` on Unix,
  `GenerateConsoleCtrlEvent` on Windows with whatever process-group setup that
  requires, documented in a comment as the Unix one is
- The tests that pin *messages and cleanup* rather than *race windows* run on
  Windows: `interrupted_pack_names_the_destination_it_did_not_write` (:127),
  `interrupted_pack_says_the_sources_were_kept` (:177),
  `interrupted_unpack_names_the_directory_it_did_not_create` (:210),
  `an_interrupt_while_remove_is_deleting_does_not_claim_the_sources_were_kept`
  (:486)
- The commit-window races (:293, :338, :381) are Unix-only with a comment
  saying why, unless the Windows delivery model can be made deterministic
- Exit code: `std::process::exit(130)` (`src/archive/mod.rs:1046`) is a POSIX
  shell convention. Decide explicitly whether Windows keeps 130 for
  cross-platform script parity or adopts something else, write the decision
  down, and assert it
- `ctrlc`'s `termination` feature is not enabled, so `SIGTERM` and Windows'
  `CTRL_CLOSE_EVENT`/`CTRL_LOGOFF_EVENT` are uncaught and `TempGuard::drop`
  never runs. Either handle them or state that a killed `xc` leaves its temp

Depends: W1, W12.

---

## E1 — `tar.zst` round-trips

The flagship format. Everything in this epic is about a `.tar.zst` crossing an
OS boundary and coming back recognisable.

### W4 — An ordinary Linux `tar.zst` restores without a warning storm · P0 · S

**As a** Windows user unpacking a colleague's archive
**I want** it to just work and exit 0
**so that** I do not think `xc` is broken on the first thing I try.

`MetadataPolicy::default()` sets `xattrs: true` and `acls: true`
(`src/plan.rs:98-99`). Any tar written on Linux with `--xattrs`, or by
`bsdtar`/`libarchive` defaults, carries `SCHILY.xattr.*` pax records. On Windows
`set_xattr` takes the `#[cfg(not(unix))]` branch
(`src/archive/attrs.rs:311-319`) and calls `metadata_issue`, which
`eprintln!`s one line **per attribute per file** and returns `dropped = true`.
That becomes `skipped += 1` at `extract.rs`'s restore loop and the process exits **2**.

A 3,000-file tree with two xattrs per file is 6,000 warning lines and a
non-zero exit on an archive that restored perfectly.

This is a policy bug, not a capability bug, and it is the cheapest P0 here.

Acceptance:

- On a platform with no xattr support, a dropped extended attribute is
  **not** a per-file warning. It is counted, and reported once in the receipt:
  `3,027 files restored; extended attributes not reproduced on Windows`
- Exit status stays **0** when the only thing "skipped" is a metadata class the
  platform cannot represent at all. `Outcome::Partial` is for a restore that
  went wrong, not for a platform that never had the feature
- `--strict-metadata` still fails, loudly and on the first one — that flag is
  the way to ask for the old behaviour
- The same rule covers POSIX ACLs (`attrs.rs:269-277`) and NFSv4 ACLs
- A regression test unpacks a committed Linux-made `tar.zst` fixture with
  `SCHILY.xattr.*` records and asserts exit 0, one summary line, and no
  per-file warnings

Depends: W1.

### W5 — Mode bits, and being honest about them · P1 · M

**As a** Windows user
**I want** to know that Unix permissions are not being applied
**so that** I do not assume a `700` directory is private.

Two halves, both currently silent.

**Restore.** `src/archive/extract.rs:697-698` is `#[cfg(not(unix))] { let _ =
policy; }`. `policy.mode` defaults to `true`, so `xc` is asked to restore mode
and discards the request without a word.

**Pack.** ``append_entry`, src/archive/tar.rs:598-614` sets mode/uid/gid from `MetadataExt`
under `#[cfg(unix)]`. Off Unix, tar-rs's `set_metadata` synthesizes: mode
`0o755`/`0o644`, uid and gid `0`. So an archive packed on Windows and restored
on Linux gets plausible-looking permissions that were invented, and `xc list -l`
(`src/archive/info.rs:354-356`) will render them as `rwxr-xr-x` with no
indication they are fiction.

Acceptance:

- Restore on Windows maps what it usefully can — the owner-write bit to the
  read-only attribute is the only honest mapping — and reports the rest as not
  reproduced, once, via W4's summary
- Pack on Windows records the synthesized modes and says so: `xc info` and the
  pack receipt state that modes are synthetic on this platform
- `xc list -l` on a Windows-created archive does not present invented mode
  strings as observed ones
- Decide and document whether a Windows pack should instead write a fixed,
  obviously-neutral mode rather than tar-rs's guess

Depends: W1, W4.

### W6 — Links, and the privilege Windows asks for · P1 · M

**As a** Windows user
**I want** symlinks and hard links to work where the OS allows it, and to fail
clearly where it does not
**so that** a restore is not quietly lossy.

Three separate problems.

**Hard links are never written.** `repeats_a_hard_link` returns `false` off
Unix (`src/archive/tar.rs:450-458`) and the link-header block is
`#[cfg(unix)]` (`:615-616`), so every name carries a full copy. The in-flight
`src/links.rs` change makes this deliberate — `number_of_links` and `file_index`
are unstable, and `None` is chosen over guessing an identity — which is the
right call and needs to be a *stated* one, not a silent size regression. A tree
with 100 hard links to a 1 GiB file becomes a 100 GiB archive.

**Symlinks need a privilege.** `src/links.rs:184-217` already returns
`ErrorKind::Unsupported` naming Developer Mode. Unprivileged symlink creation
requires Developer Mode or `SeCreateSymbolicLinkPrivilege`; without it, a
restore of an ordinary Linux archive fails partway.

**Junctions and reparse points are unclassified.** `is_reparse_point`
(`src/links.rs:172`) exists, is documented as classifying junctions on extract,
and has no callers. On pack, a junction will be followed or archived as a
directory with no note.

Acceptance:

- Hard-link folding off on Windows is documented in W18 with its consequence
  (archive size), and `xc info`/the pack receipt name it when the source tree
  actually contains multiply-linked files — detectable without a stable inode
  API by noticing identical size+mtime+content is *not* good enough, so state
  plainly that xc does not detect them
- A symlink member that cannot be created produces one clear error naming
  Developer Mode and the member, and the conflict/`--skip` policy applies —
  it does not abort a 10,000-file restore at file 3
- `--dereference` is offered in that error as the way to pack a tree without
  needing the privilege on restore
- Junctions and reparse points encountered on **pack** are classified: either
  archived as the directory they point at, refused, or skipped with a note —
  and `is_reparse_point` is wired into that decision or deleted (W1)
- Round-trip tests for both, gated on the privilege being available, skipped
  with a stated reason when it is not

Depends: W1, W2.

### W7 — A three-way round-trip fixture matrix · P1 · M

**As a** maintainer
**I want** archives made on each OS exercised on the other two
**so that** "it round-trips" is a test result and not a belief.

This is the half of backlogv2's A27 that is pure test infrastructure, and it is
what turns W4–W6 from claims into contracts.

Acceptance:

- A committed fixture set of `tar.zst` archives produced on Linux, macOS and
  Windows over the same source tree — including symlinks, hard links, xattrs,
  a sparse file, a Unicode name, a name with a `\` in it, and a deep path
- Each CI lane unpacks all three and asserts the documented outcome for that
  platform pair, including which metadata classes are expected to be dropped
- The fixtures carry a generator script so they can be regenerated rather than
  being opaque binaries
- `tar -xf` on Linux against the Windows-produced fixture succeeds — the
  interoperability promise is with `tar`, not just with `xc`
- Sub-second mtime is asserted lost on every pair: xc writes GNU headers via
  `Header::new_gnu()` and never emits a pax `mtime` record, so mtime is
  whole-seconds everywhere (`tar_mtime`, src/archive/extract.rs:2215)

Depends: W1, W2.

---

## E2 — Names Windows can actually create

`sanitize.rs` already refuses the *dangerous* names. It does not yet refuse the
*impossible* ones.

### W8 — Refuse names Windows cannot create, before writing any · P0 · M

**As a** Windows user
**I want** an archive with an unwritable member name refused up front
**so that** I do not get a half-extracted tree and `ERROR_INVALID_NAME`.

`normalize_member` (`src/archive/sanitize.rs:117-147`) already walks every
component:

```rust
for component in portable.split('/') {
    if is_reserved_device_name(component) {
        return Err(Error::unsafe_path(path, "Windows reserved device name"));
    }
}
```

That loop is the right place and costs nothing extra. It currently checks one
thing. Three more belong in it.

**Illegal characters.** `< > : " | ? *` and control bytes `0x01`–`0x1F` are
legal on Unix and rejected by NTFS. Only `\0` is checked
(`sanitize.rs:118-120`).

**Trailing dots and spaces.** `is_reserved_device_name` trims them
(`sanitize.rs:92-96`) but only to compare against the device list. A member
literally named `report.` is accepted, and `CreateFileW` silently strips the
dot — so `report.` and `report` become the same file. Two distinct members
overwrite each other, and `MemberPlan` (`sanitize.rs:32-60`) does not see the
collision because `portable_collision_key` does not fold it.

**Alternate Data Streams.** The only `:` check looks at byte offset 1 of the
whole path (`sanitize.rs:136-140`). `docs/notes.txt:secret` passes, and on
Windows writes a hidden stream on `notes.txt` rather than a file.

Acceptance:

- The existing component loop additionally rejects `< > : " | ? *`, bytes
  `0x01`–`0x1F`, and a component with a trailing `.` or space
- `portable_collision_key` (`sanitize.rs:72-83`) folds trailing dots and spaces
  so `report.` and `report` collide in `MemberPlan::add` and are refused as a
  collision rather than discovered at install time
- These run on **all** platforms, like the existing UNC/drive/device checks, so
  a Linux box writing to a mounted NTFS share is covered — with `--force` or an
  explicit escape hatch for a Unix-to-Unix restore that legitimately wants
  `a<b`
- The error names the member and the reason, in S9's format, and the preflight
  refuses **before the first byte is written**, consistent with backlogv2 A3
- The comment at `sanitize.rs:121-124` is corrected: it claims a non-UTF-8 path
  "cannot spell the ASCII-only Windows prefixes or reserved device names," but
  a path that is non-UTF-8 *overall* can still have an ASCII component —
  `dir\xff/NUL` is both. Run the component checks on the lossy rendering
  regardless of whether `to_str()` succeeded
- Tests in the `sanitize.rs:446-509` style for each new rejection

### W9 — Long paths · P1 · M

**As a** Windows user restoring a deep tree
**I want** paths over 260 characters to work
**so that** a `node_modules` tarball is not a partial restore.

There is no `MAX_PATH`, `260`, `\\?\` or `ENAMETOOLONG` handling anywhere in
`src/`. Two things make this worse than the bare limit:

- Staging adds depth *on top of* the destination: `.xc-stage-XXXXXX/`
  (`src/archive/extract.rs:1498`) and, under `--overwrite`,
  `.xc-stage-XXXXXX/.xc-backup/<rel>` (`:1806`). A member comfortably under the
  limit in its final location can exceed it while staged.
- `canonical_future_path` (`src/archive/extract.rs:2143`) calls
  `.canonicalize()`, which on Windows already returns a `\\?\C:\…` verbatim
  path — so much of the plumbing already tolerates the prefix, but every
  user-facing `.display()` downstream will print it.

Acceptance:

- Long-path support is enabled where the OS allows (manifest declaration and/or
  `\\?\` prefixing), and the staging overhead is accounted for in the check
  rather than the final path alone
- Where a path cannot be created, the failure is a named preflight refusal
  (W8's mechanism), not a mid-restore `ERROR_INVALID_NAME`
- User-facing paths are printed without the `\\?\` prefix; the prefix is an
  implementation detail
- `--strip-components` and the derived-destination rules (backlogv3 U9) are
  offered in the error as the way to shorten

Depends: W8.

### W10 — Non-UTF-8 member names stop being silently mangled · P2 · M

**As a** Windows user unpacking an archive from a Shift-JIS or Latin-1 system
**I want** to be told the names could not be represented
**so that** I do not end up with a tree full of `<?>`.

`path_from_bytes` has five copies (`src/archive/extract.rs:2477`,
`smart.rs:302-312`, `info.rs:1282-1292`, `cat.rs:314-324`,
`source.rs:342-352`). Each is `OsStr::from_bytes` on Unix and
`String::from_utf8_lossy` off it. The lossy path is silent: names become
U+FFFD runs and are created on disk that way, with no diagnostic and no
collision detection between two different names that mangle to the same thing.

Acceptance:

- Lossy decoding of a member name is reported — once, with a count, in the
  receipt — and the mangled names are listed under `--verbose`
- Two distinct raw names that mangle to the same string are a collision, caught
  by `MemberPlan` rather than silently overwriting
- The five copies of `path_from_bytes` become one shared helper — the drift
  risk across five identical functions is its own defect (cf. SHIP-BACKLOG S26
  on the three suffix tables)
- On the write side, tar delegates to tar-rs's `path2bytes`, which **errors** on
  a non-Unicode Windows path; that error is caught and reported in xc's own
  voice naming the file

Depends: W1.

---

## E3 — Restores as safe on Windows as on Unix

backlogv2's A2 and A4 bought transactional extraction and race-resistant
writes. Both are `#[cfg(unix)]`.

### W11 — The staged commit is atomic on Windows too · P0 · L

**As a** Windows user
**I want** the same no-silent-overwrite guarantee Linux gets
**so that** the safety contract does not depend on where I ran it.

On Unix, `link_staged_leaf` (`src/archive/extract.rs:1992-2007`) uses `linkat`
*without* `AT_SYMLINK_FOLLOW`. The comment above it is explicit: this is an
atomic no-replace install, so an attacker who creates the destination first
wins with `EEXIST` rather than being silently overwritten. It replaced a racy
`exists()` probe deliberately.

Off Unix, `move_staged_leaf` (`:2028-2031`) is a bare `fs::rename`, which on
Windows maps to `MoveFileExW(MOVEFILE_REPLACE_EXISTING)` and **silently
overwrites** — and the non-Unix `commit_leaf` (`:1640-1667`) reintroduces
exactly the `final_path.exists()` probe the Unix path removed. The same applies
to `move_existing_to_backup` (`:2045-2048`), whose Unix version uses `renameat`
from an `O_NOFOLLOW` directory descriptor and whose Windows version resolves the
full path with no no-follow protection.

Acceptance:

- The Windows leaf install is atomic and no-replace: `CreateHardLinkW` mirroring
  `linkat`, or `MoveFileExW` **without** `MOVEFILE_REPLACE_EXISTING`, so an
  existing destination fails rather than being overwritten
- The `exists()` probe at `extract.rs:1719` is removed, as it was on Unix
- Directory traversal during commit gets whatever no-follow equivalent Windows
  offers (`FILE_FLAG_OPEN_REPARSE_POINT`), so the directory-substitution race
  the Unix path is hardened against is hardened against here
- `commit_temp`'s `#[cfg(windows)]` `remove_file`-then-`rename`
  (`src/archive/mod.rs:926-929`) is revisited: it is a TOCTOU window, it fails
  if the destination is a directory, and it fails with a sharing violation if
  anything has the file open. `MoveFileExW` with `REPLACE_EXISTING` is the
  single-call version
- `tests/restore_safety.rs`'s five `#[cfg(unix)]` cases get Windows
  counterparts
- `src/archive/tar.rs:542-556`: the `O_NOFOLLOW` symlink-substitution defence on
  the **pack** read has no Windows equivalent today (plain `File::open`). Either
  implement it or record the gap in W18

Depends: W1, W2.

### W12 — Ctrl-C removes the temp it says it removed · P0 · M

**As a** Windows user who pressed Ctrl-C
**I want** the partial archive actually gone
**so that** the message is true.

`remove_temp_path` (`src/archive/mod.rs:1051-1061`) is called from inside the
signal handler, which then calls `std::process::exit(130)` while the worker
thread still holds the archive open. On Unix, unlinking an open file is fine —
the whole design depends on it, and `Cargo.toml:74-81` documents keeping
`panic = "unwind"` specifically so `TempGuard`'s `Drop` runs.

On Windows, `DeleteFileW` against a handle opened without `FILE_SHARE_DELETE`
fails with `ERROR_SHARING_VIOLATION`. `std::fs::File` does not set that flag.
The errors are swallowed by `let _ =` at `mod.rs:1054,1057` — so every
`DEST.xc-tmp-<pid>` and `.xc-stage-*` survives Ctrl-C **while `xc` prints that
it removed them**. That is precisely the misreport `mod.rs:932-936` records
being fixed for the rename case.

Acceptance:

- Writer handles for the temp archive and staging tree are opened with
  `FILE_SHARE_DELETE` on Windows (`OpenOptionsExt::share_mode`), so deletion
  while open succeeds
- `remove_temp_path` stops swallowing errors: a failed removal changes the
  message from "partial file removed" to naming what was left behind — the
  interrupt contract from backlogv3 U6 is that it says what it removed *and*
  what it left
- Existing assertions that already cover this get a Windows lane:
  `tests/create.rs:63` (no leftover `xc-tmp`), `tests/extract.rs:285` (no
  leftover `.xc-stage-`), `tests/errors.rs:110`
- Anonymous spool files (`tempfile::tempfile()` at `src/links.rs:157`,
  `source.rs:185`, `sparse.rs:226`, `archive/cat.rs:148`, `tar.rs:736`) are
  created-and-deleted-by-name on Windows rather than `O_TMPFILE`; confirm they
  do not linger after a kill, or say that they do

Depends: W1.

### W13 — Sharing violations are a named error · P2 · S

**As a** Windows user whose antivirus is scanning the file xc just wrote
**I want** a diagnosis, not `os error 32`
**so that** I know to retry rather than to file a bug.

Windows fails operations Unix allows: renaming over an open file, deleting an
open file, replacing a directory. `ERROR_SHARING_VIOLATION` (32) and
`ERROR_LOCK_VIOLATION` (33) are routine on a machine with a real-time scanner or
an Explorer preview handler.

Acceptance:

- Errors 32 and 33 get an S9-style message naming the file and the likely cause
  (another process has it open — antivirus, an editor, Explorer), and the
  suggested next command
- A bounded retry with backoff on the commit path, since these are usually
  transient, with the retry visible in `--explain`
- `src/backup.rs:2488` renames from `tempfile::tempdir()` (system temp) into the
  user's destination — a cross-volume rename that fails with `EXDEV` on Unix and
  `ERROR_NOT_SAME_DEVICE` on Windows whenever temp is a different filesystem.
  **This is a live bug on every platform**, not just Windows; fold the fix in
  here (copy-then-remove fallback, or stage on the destination volume as
  `extract.rs`'s `nearest_existing_dir` already does)

Depends: W11.

---

## E4 — The terminal

backlogv3 made "silence is a decision, never a default" a rule. On Windows,
`xc` is currently silent by accident and cannot be answered.

### W14 — The progress bar renders on Windows terminals · P0 · S

**As a** Windows user packing something big
**I want** the bar backlogv3 built
**so that** the reason to use `xc` is visible on my platform too.

`term_is_dumb()` (`src/progress.rs:1083-1088`) returns `true` when `TERM` is
unset. `TERM` is normally unset in `cmd.exe` and PowerShell. So
`ProgressMode::Auto` (`:1065`) always resolves to `Render::Plain` on Windows and
the bar backlogv3's whole E0 epic built **never appears**.

The `TERM`-unset rule was written for a Unix dumb terminal (backlogv3 U5) and is
simply wrong off Unix.

Acceptance:

- `term_is_dumb()` is Unix-only reasoning; on Windows, capability is decided by
  whether the console accepts virtual terminal sequences
  (`ENABLE_VIRTUAL_TERMINAL_PROCESSING`), not by `TERM`
- VT processing is enabled at startup on Windows where available, so Windows
  Terminal and modern conhost get the bar; where it is not, `Plain` is chosen —
  which is the same one-way honest fallback, reached by the right question
- `NO_COLOR` still wins (`progress.rs:1090-1092`)
- The bar's `progress_chars("#>-")` is already ASCII, so no codepage work is
  needed — confirm rather than assume
- backlogv3's post-v3 note ("Windows console (Windows Terminal vs. conhost)
  snapshots once A27 has a Windows CI lane", backlogv3.md:1562-1563) is
  discharged here: U7's pty snapshot tests get a Windows counterpart at two
  widths, with and without color

Depends: W1.

### W15 — The prompt has a console to read from · P0 · S

**As a** Windows user offered a free destination name
**I want** to be able to say yes
**so that** the U10 affordance exists on my platform.

`src/prompt.rs:41` opens `/dev/tty`, by design — the module doc explains the
answer must never come from stdin. On Windows that open always fails, so
`confirm()` returns `false` unconditionally and every prompt in the tool
silently answers "no". The U10 "this name is taken, may I use the free one?"
flow is dead.

Acceptance:

- On Windows the console is opened as `CONIN$`/`CONOUT$`, preserving the
  never-read-stdin property the module was built on
- When there is genuinely no console (a service, a redirected job), the failure
  is the documented non-interactive default with a stated reason — not a silent
  "no"
- `tests/prompt.rs` is `#![cfg(unix)]` (forkpty); a Windows equivalent covers at
  minimum: prompt appears, `y` accepts, `n` declines, no-console defaults
- `rpassword::prompt_password` (`src/password.rs:63`) is cross-platform —
  confirm it reads from the console and not stdin on Windows
- `--password-fd` stays a clean usage error (`src/password.rs:95`); W18 records
  it, and names the Windows alternative

Depends: W1.

### W16 — Copyable commands, and completions for the shells Windows has · P1 · M

**As a** PowerShell user
**I want** the suggested command to paste and run
**so that** backlogv3's "suggestions are commands" rule holds here.

`quote_windows` (`src/shell.rs:125-141`) exists and has **zero** round-trip
coverage — its Unix counterpart is tested against a real `sh`
(`src/shell.rs:196,204`), and this one has never been executed. It also
`to_string_lossy`s the path, where the Unix side has a careful `\xNN`
byte-escaping path, so a non-representable path yields U+FFFD instead of a
visible escape and `unpastable_note` may not fire.

Separately, `docs/generated` ships a roff man page, bash, zsh and fish
completions (`scripts/xc_docs.rs:329,370` and peers). Windows has none of those
shells by default.

Acceptance:

- `quote_windows` is round-trip tested against real `powershell.exe` and
  `cmd.exe` on the Windows lane, the way the Unix one is tested against `sh` —
  paths with spaces, quotes, `&`, `^`, `%VAR%`, a leading `-`
- `quote_windows` gets the same non-representable-path treatment as the Unix
  side, so `unpastable_note` fires when it should
- A PowerShell completion (`Register-ArgumentCompleter`) is generated into
  `docs/generated` alongside the others, and `docs_generation` asserts it
  current
- Which shell to quote for is decided by the platform, and the decision is
  stated — `xc` on Windows running under Git Bash is a real case

Depends: W1.

---

## E5 — Shipping it

### W17 — Release artifacts and an install route · P1 · M

**As a** Windows user
**I want** a binary
**so that** "supported" means something I can download.

SHIP-BACKLOG.md S12 names the target set as "macOS (arm64, x86_64) and Linux
(x86_64, arm64)". Windows is not in it, and there is **no release workflow at
all** — no tag trigger, no artifact upload, and nothing that invokes
`--profile dist` despite `Cargo.toml:90-93` defining it.

Acceptance:

- `x86_64-pc-windows-msvc` and `aarch64-pc-windows-msvc` join the release
  target set in S12, built with `--profile dist`
- Artifacts are `.zip` with checksums, matching the platform convention
- The README install section (README.md:83-88) states supported platforms
  explicitly — it currently names none
- A smoke test runs the built Windows binary: `xc pack`, `xc unpack`,
  `xc check`, `xc info` on a fixture, asserting exit 0
- Decide whether `rar` is on by default in the Windows build (see W19)

Depends: W1, W2.

### W18 — A COMPATIBILITY matrix that states what Windows does not do · P1 · S

**As a** Windows user
**I want** one table
**so that** I know before I trust it.

Every degradation named in this backlog is currently discoverable only by
reading `cfg` attributes. The README's only platform-specific prose is about
macOS `com.apple.provenance` (README.md:330-341).

Acceptance:

- A COMPATIBILITY section with a row per capability and a column per platform:
  file mode, ownership, xattrs, ACLs, sparse detection, hard-link folding,
  symlinks, special files (fifo/device), sub-second mtime, `--password-fd`,
  atomic no-replace install, Ctrl-C cleanup, long paths
- Each Windows "no" links to the reason — an unstable std API, a missing OS
  primitive, or a deliberate choice — rather than just being blank
- The `\` folding trade is stated: `sanitize.rs:128-132` rewrites `\` to `/` on
  every platform, so a **legitimate Unix filename** containing a backslash is
  split into a directory and a file. That is a deliberate exchange of Unix
  fidelity for Windows safety and it is currently undocumented
- The receipt and `--explain` reference the section when they report a dropped
  metadata class (W4's summary line)
- `docs/tar-migration.md` gets the Windows equivalents of its `tar` command
  translations

Depends: W4, W5, W6.

### W19 — `rar` on MSVC · P2 · S

**As a** Windows user
**I want** RAR reading, or a clear statement that the Windows build lacks it
**so that** the feature set is not silently different per platform.

`unrar-ng` is default-on (`Cargo.toml:60-61`) and vendors RARLAB's C++, which
has official MSVC support — and `unrar-ng-sys` already depends on `winapi`, so
a Windows path is intended upstream. Whether it builds on the CI runner is
unknown; W1 explicitly does not block on it.

Acceptance:

- Either `--all-features` builds and `tests/rar.rs` passes on Windows, or the
  Windows release build ships `--no-default-features`-style without RAR and
  W18's matrix says so
- A RAR encountered by a build without the reader still reports the format by
  name rather than "unrecognized" — the existing contract, confirmed on Windows

Depends: W1.

---

## Delivery slices

### Slice 1 — Find out how bad it is

W1, then W2.

Nothing else can be started honestly. W1's real output is not a green check —
it is the **list of Rust errors nobody has seen yet**, which will reorder
everything below it. Expect this slice to change this document.

### Slice 2 — The first session stops being embarrassing

W4, W14, W15.

Three P0 stories, all small, all fixing something that makes `xc` look broken
rather than limited: an exit-2 warning storm on a perfectly good archive, no
progress bar, and prompts that answer themselves. W4 is a policy change of a
few lines and buys the most.

### Slice 3 — Names and safety

W8, W11, W12, then W9.

W8 before W11: refusing an impossible name at preflight is cheaper than making
the install path atomic, and it removes a whole class of mid-restore failure
first. W12 pairs with W11 because both are about the commit path, and W3's
tests land on top of them.

### Slice 4 — Fidelity, stated

W5, W6, W7, W18.

W7 is the one that makes W5 and W6 verifiable; W18 is what they are for. This
slice is where "Windows support" stops meaning "it runs" and starts meaning "you
know what you get."

### Slice 5 — Shipping

W17, W16, W3, then W13, W10, W19.

### Post-Windows depth

`FSCTL_QUERY_ALLOCATED_RANGES` for real sparse detection (the in-flight
`sparse.rs` comment already names it); NTFS ADS and Windows ACLs as a stored
metadata class rather than a documented gap; a stable-API revisit of hard-link
folding once `windows_by_handle` lands.

## Cross-cutting rules

- **A branch that has never been compiled is a comment.** No `cfg(windows)`
  arm counts as done until CI has built it; none currently has.
- **Portable checks stay portable.** `sanitize.rs`'s Windows rejections run on
  every platform because a Linux box can write to an NTFS share. Adding Windows
  support never narrows a check to `cfg(windows)`.
- **A missing capability is not a failed operation.** Exit 2 means the restore
  went wrong. A platform that never had xattrs is not a partial restore; it is
  a documented difference, reported once.
- **Say it once, with a count.** Per-file warnings for a platform-wide gap are
  noise. The receipt carries the summary; `--verbose` carries the list.
- **Windows gets its own implementation, not a weakened shared one.** The
  `linkat` commit stays on Unix exactly as it is; Windows gets an atomic
  no-replace install of its own.
- **Degradations are documented before they ship.** Every `cfg(not(unix))`
  fallback that loses information has a row in W18's matrix.
- **The archive is still a tar.** Nothing here changes the tar stream, the
  codec, or the container. A Windows-made `tar.zst` opens with `tar -xf`.
- **Not a rewrite.** Where Windows genuinely cannot do something, the answer is
  a clear error and a documented row, not an emulation layer.

## Explicit non-goals

- WSL. `xc` under WSL is a Linux build and needs nothing from this backlog
- Reproducing POSIX permissions, ownership, or ACLs on NTFS via any mapping
  layer; W5 maps the read-only bit and stops
- Storing Windows-native metadata (ADS, NTFS ACLs, file attributes) *in* the
  archive — that would change the tar stream, and it is post-Windows depth
- 8.3 short-name aliasing as a collision class
- `cmd.exe`-era console support below what enables VT processing; conhost on a
  current Windows is the floor
- Cross-compiling Windows binaries from Linux or macOS; the lane is a Windows
  runner
- Making Windows fast. Thread counts, codec tuning and syscall budgets belong
  in [SHIP-BACKLOG.md](SHIP-BACKLOG.md) and
  [BENCHMARKS-BACKLOG.md](BENCHMARKS-BACKLOG.md); this backlog may report a
  duration, it does not try to shorten one
