# xc — archive engine backlog for the GUI

Audit date: 2026-12-06. Based on the current source in this directory, the
[README](README.md), [plan.md](plan.md) and the docs it links. This backlog
turns `xc` from a capable command-line archiver into a **full-featured archive
engine that a Rust GUI can embed**. `xct` (the GNU tar port) keeps its own
parity roadmap in [plan.md](plan.md); nothing here depends on finishing it.

The product questions for this backlog:

> Can a desktop app open any common archive, show what is inside within a
> moment, preview a file, extract exactly the selection the user dragged out,
> and create or edit an archive, with live progress, cancellation, passwords
> and conflict prompts, without ever blocking its UI thread or trusting the
> archive?
>
> Does every operation the GUI offers exist first as a tested engine call, so
> the GUI only renders and asks questions?

## Target experience and ownership

The GUI is a Rust desktop app. It is expected to sit beside the xsync two-pane
transfer app (see `xsyncv4/backlog-gui.md`) and to share its conventions:
explicit jobs, revision-bound conflict decisions, typed outcomes and
macOS/Linux first. In a pane, an archive behaves like a folder: browse it, open
or preview a member, drag a selection out, drop files in, extract here, compress
a selection, test it, convert it.

| The GUI owns | `xc` owns |
|---|---|
| Windows, panes, trees, icons, thumbnails and previews | Detecting, opening, indexing and reading archives |
| Selection, drag and drop, keyboard shortcuts | Selective, safe, transactional extraction |
| Conflict and password dialogs, the "apply to all" UI | The questions, their scopes, and what each answer does |
| Job queue display, notifications, history | Jobs: progress events, cancellation, typed results |
| Keychain and credential storage | Using a password once and forgetting it |
| Translation of messages | Stable codes and parameters for every message |
| Preferences UI | Validated option structs and per-format capabilities |

Priorities in this backlog:

- **P0: GUI gate.** Must be done before GUI development starts. Without it the
  GUI would have to reimplement engine behaviour or work around blocking,
  printing or global state.
- **P1: full-featured v1.** Needed before the GUI ships its archive features.
  These can proceed in parallel with early GUI work.
- **P2: depth.** Valuable after v1.

Sizes are S (days), M (a week or two), L (several weeks). IDs are stable;
ordering is in [Delivery slices](#delivery-slices).

## Starting point

Do not restart these as missing features; extend them.

| Existing capability | Evidence | Gap for the GUI |
|---|---|---|
| Create, list and extract tar (plain, gz, bz2, xz, zst), ZIP/ZIP64, 7z; read RAR4/RAR5; RAR creation through RARLAB | `src/archive.rs`, `src/native.rs`, [formats](docs/formats.md), [interoperability](docs/interoperability.md) | Only whole-archive extraction; no test, info, edit or convert command; encrypted members are rejected (`native.rs`, "encrypted archive member … is not supported") |
| Per-backend capability description (read access, write staging, metadata, progress) | `archive::Capabilities`, [archive engine](docs/archive-engine.md) | Not yet surfaced as a queryable contract covering methods, encryption, editing and limits |
| Streaming entry visitor with partial member reads | `archive::visit`, `entry::EntryContent` | One sequential pass per call; no index, random access or cached listing; `Entry` carries only path, kind, size, mode and mtime |
| Destination-confined extraction with capability-based writes, sparse files, xattrs, ACLs, SELinux | `src/entry/extract.rs`, [restore policies](docs/restore-policies.md) | Conflict modes are GNU tar flags and crate-private (`Existing`); writes go in place with no staging or rollback for `xc` |
| Atomic publication of created archives; failure and cancellation keep the old file | CORE-4 in [plan.md](plan.md) | Cancellation is a process-wide SIGINT flag (`INTERRUPTED` in `src/lib.rs`), not per job |
| Current-file and total progress with rate and ratio | `src/progress.rs`, PROG-1..3 | Progress is an `indicatif` renderer behind `Rc<RefCell<…>>`: not `Send`, no event stream |
| Shared format detection by content and suffix | `Format::detect`, `Format::from_path` | Fine for the GUI; needs a cheap "is this an archive?" probe API |
| 207 tests, interoperability fixtures, malformed-input fixtures, memory checks | `tests/cli.rs`, `tests/progress_tty.rs`, [performance](docs/performance.md) | Tests drive the CLI; no fuzzing, no API-level tests, Linux x86-64 only |

Constraints found in the audit that shape several stories:

- The library crate also contains the whole `xct` frontend (`src/tarcli*`,
  about 15,700 lines) and prints to stdout or stderr in roughly 75 places.
  An embedding app must not get terminal output, signal handlers or
  `process::exit` from its engine.
- Errors are `anyhow` strings. A GUI cannot reliably tell "wrong password" from
  "corrupt member" from "disk full".
- Codecs run single-threaded. xz, zstd and 7z creation leave most cores idle.
- ZIP, 7z and RAR use the system libarchive and require an installed UTF-8
  locale (`native.rs`). A desktop app cannot rely on either.
- Only x86-64 GNU/Linux is packaged and tested. The xsync GUI targets macOS
  and Linux.
- Until 2026-12-06 the GitHub repository held a different, older xc
  codebase, which xsyncv4 still pins as `third_party/xc`. It now lives on the
  [`legacy`](https://github.com/s4njee/xc/tree/legacy) branch and the
  `legacy-final` tag, with its own
  [backlogv2](https://github.com/s4njee/xc/blob/legacy/backlogv2.md). Ideas
  from that backlog are reused below where they still apply; its "Done" marks
  do not carry over to this code.

## What "GUI-ready" means

GUI development can start when every P0 story is done and:

1. **Embeddable.** `xc-core` builds without `clap`, `indicatif` or `console`,
   never writes to stdout or stderr, installs no signal handler, never calls
   `process::exit`, and all its job types are `Send`.
2. **Observable.** Every long operation emits a documented stream of typed
   progress events and ends in a typed result. The CLI renders the same events.
3. **Controllable.** Any job can be cancelled within 250 ms of the request and
   leaves the filesystem as documented.
4. **Browsable.** A 100,000-entry ZIP lists its first screen of entries in
   under 100 ms and its whole tree in under 1 s on a mid-range laptop, with
   bounded memory per entry.
5. **Safe.** Selective extraction is transactional, confined, limited against
   bombs, and asks the caller about conflicts and passwords instead of
   guessing.
6. **Portable.** The same engine builds, tests and ships on Linux and macOS
   (x86-64 and arm64) with no system libarchive or locale requirement.
7. **Proven.** A headless reference client exercises every engine call the GUI
   will use, and fuzzing runs on every reader.

---

## E0 — Foundations and decisions

### FND-1 — Put xc under version control and pick the canonical repository · P0 · S

**Why:** this tree was not under version control, and GitHub's `s4njee/xc`
held the older codebase that xsyncv4 pins. GUI work needs one history, CI and
tags to depend on.

**Done when:**

- This tree is committed with its history decision recorded: either it
  becomes `main` of `s4njee/xc` (the old code moves to a `legacy` branch or
  tag) or it gets a new repository.
- The old `backlogv2.md` is archived with a pointer to this backlog.
- CI runs on every push and pull request.

**Progress (2026-12-06).** This tree is now `main` of `s4njee/xc`. The old
codebase, including `backlogv2.md`, is preserved on the `legacy` branch and
the `legacy-final` tag (the commit xsyncv4 pins). The existing `Rust CI`
workflow runs on every push and pull request. Remaining: point xsyncv4 at
the new history (INT-4) and decide what happens to the old feature branches
(`muse`, `u1-progress`, `xcalibur`).

### FND-2 — Record the architecture decisions the GUI depends on · P0 · S

**Why:** several stories below branch on a few choices that should be made
once, written down, and not relitigated per story.

**Decide and record (ADRs in `docs/adr/`):**

1. **Integration model.** Recommended: the GUI links `xc-core` in process for
   speed and simplicity, and can run any job in the out-of-process worker of
   API-9 when the archive is untrusted or handled by C code (libarchive).
2. **Platforms.** Recommended: Linux and macOS on x86-64 and arm64 for v1, to
   match the xsync GUI; Windows as a P2 follow-on (PLT-4).
3. **Backends.** Keep libarchive for reading ZIP, 7z, RAR and the read-only
   formats, statically vendored (PLT-2). Decide per feature whether writing
   uses libarchive or a Rust crate (`zip` for AES and in-place edits,
   `sevenz-rust2` for 7z AES). Raising the MSRV from 1.85 to what
   `sevenz-rust2` needs (1.93) is acceptable for a GUI-era release.
4. **Async model.** The engine is synchronous and thread-based. Jobs run on
   engine-owned threads and report through channels, so the GUI can use any
   UI toolkit or async runtime.
5. **Versioning.** `xc-core` follows semver from 0.x with a written stability
   policy (API-10).

**Done when:** each ADR is merged and linked from the README.

**Progress (2026-12-06).** The five decisions above are recorded as accepted
ADRs 0001–0005 in [`docs/adr/`](docs/adr/README.md), with the recommended
choice in each, plus ADR 0006 for the workspace layout of FND-3. The README
links the index. Remaining: merge.

### FND-3 — Split the workspace: engine, `xc`, `xct` · P0 · L

**Why:** the library crate today contains the `xct` frontend, terminal
rendering and CLI parsing. The GUI must depend on an engine, not on two
command lines.

**Scope:**

- `crates/xc-core`: formats, codecs, entry model, walking, extraction, jobs,
  events, errors. No `clap`, `indicatif`, `console` or `shlex`.
- `crates/xc-cli`: the `xc` binary. Renders `xc-core` events with `indicatif`.
- `crates/xct`: the GNU tar frontend (`src/tarcli*`), the tape and RMT code
  and the C shims, depending on `xc-core`.
- Cargo features to trim the engine: `rar-create`, `bzip3`, `tape` (Linux),
  `libarchive` (on by default).

**Done when:**

- `cargo tree -p xc-core` shows no CLI or terminal crate.
- A lint test fails the build if `xc-core` contains `println!`, `eprintln!`,
  `io::stdout()`, `io::stderr()`, `process::exit` or `sigaction`.
- All existing tests still pass, unchanged in what they assert.

**Progress (2026-12-06).** Done in the working tree, not yet merged. The
repository is a virtual workspace of `crates/xc-core`, `crates/xct` and
`crates/xc-cli` ([ADR 0006](docs/adr/0006-workspace-layout.md)).

- `cargo tree -p xc-core -e normal` has no `clap`, `indicatif`, `console`
  or `shlex`; CI fails if one appears. (`shlex` still reaches the engine's
  *build* graph through `cc`, a build dependency of the C codec crates.)
- `crates/xc-core/tests/no_terminal_output.rs` fails the build on
  `println!`, `eprintln!`, `print!`, `eprint!`, `dbg!`, `io::stdout()`,
  `io::stderr()`, `process::exit`, `process::abort`, `sigaction` or
  `libc::signal` in engine source outside unit tests.
- The same 203 tests pass, plus the lint test, on 1.85.1 and stable; the
  Linux bundle builds and its smoke test passes.
- Progress goes to a `progress::Observer`; the `indicatif` renderer moved to
  `xc-cli`. Engine warnings are typed `diagnostics::Warning`s that `xct`
  prints with the old wording. Stream output is a caller-supplied
  `Sink::Stream`, and SIGINT handling moved to `xc-cli`, which calls
  `xc_core::request_interrupt`.
- Features: `libarchive` and `rar-create` (`xc-core`, default on), `tape`
  (`xct`, default on, which compiles the tape ioctls out when off). The
  bzip3 feature keeps its `experimental-bzip3` name, because a test, the man
  page and the docs use it.
- Both programs are built by `xc-cli`, so its integration tests can run `xc`
  and `xct` together; `crates/xct` is the frontend library.

Left for later stories: the warning handler and interrupt flag are still
process-wide (API-2, API-3); the RAR helper's stderr is still inherited from
the process (API-5); `Format::capabilities` does not yet say when a feature
is compiled out (API-8); engine items that `xct` needed are now `pub` and
unstable until API-10.

---

## E1 — Embeddable engine API

### API-1 — Job requests and handles · P0 · L

**Why:** the GUI starts work and then watches it. Today each operation is a
blocking function that renders its own progress.

**Scope:** one request type per operation (`Open`, `List`, `Extract`,
`Create`, `Test`, `Edit`, `Convert`, `Compress`, `Decompress`), each a plain
struct with validated options and `serde` support. `Engine::start(request)`
returns a `JobHandle` with `events()`, `cancel()`, `wait()` and an ID. Blocking
convenience wrappers keep simple callers simple and back the CLI.

**Done when:**

- The `xc` CLI is reimplemented on these calls with no behaviour change in
  `tests/cli.rs`.
- Requests round-trip through `serde_json`, so the GUI can persist its queue.
- Invalid option combinations fail at request validation with a typed error,
  before any I/O.

**Progress (2026-12-06).** `xc_core::job` has a `Request` per operation
(`Open`, `List`, `Extract`, `Create`, `Test`, `Edit`, `Convert`, `Compress`,
`Decompress`), each plain data with `serde` support, tagged by `op` in JSON.
`Request::validate` checks format, level and availability without touching
the filesystem. `Engine::start` validates, then runs the job on its own
thread with its own cancel token and event channel, and returns a
`JobHandle` with `id()`, `events()`, `cancel()` and `wait()`; a cancelled
job's result is an error of kind `Cancelled`. `job::run` runs a request on
the caller's thread, and `Engine::run` blocks on a started job. The `xc` CLI
builds a request from its arguments and calls `job::run`; `tests/cli.rs`
passes unchanged. List, test and extract jobs report one entry per member,
and decompression reports bytes. `crates/xc-core/tests/jobs.rs` round-trips
every request through `serde_json`, checks that invalid requests fail before
any I/O, runs each operation as a job, and cancels one. [docs/jobs.md](docs/jobs.md)
documents the API. Remaining: `Edit` is refused until CRT-4; `Convert`
stages through a temporary directory until CRT-5; read jobs do not count
bytes until the readers expose their input (BRW-2); the outcome becomes a
full result with API-7, which also carries per-entry diagnostics.

### API-2 — Thread safety and no global state · P0 · M

**Why:** a GUI runs several jobs at once (browse one archive while extracting
another) and moves handles between threads.

**Scope:** replace `Rc<RefCell<…>>` in progress, the tar volume and wire code,
and `entry/atime.rs` with `Arc` and `Mutex`, or with per-job ownership. Remove
`static INTERRUPTED` from the engine path (API-3). Audit `unsafe` FFI to
libarchive for thread-safety: one `struct archive` per thread, never shared.

**Done when:**

- `JobHandle`, requests, events, results and errors are `Send + Sync`,
  enforced by compile-time assertions.
- A stress test runs 32 mixed jobs concurrently in one process and checks
  every output byte for byte.

**Progress (2026-12-06).** The engine has no process-wide state left. The
diagnostics handler is per thread, like the cancel token: `diagnostics::scope`
installs it for one job, and `xct` runs inside one. `progress::Observer` is
`Send + Sync` and `Progress` holds an `Arc`; the CLI's renderer keeps its
state in a `Mutex`. The tar volume tracker uses `Arc` instead of `Rc`; its
remaining `Cell`/`RefCell` state is owned by one job, so it is `Send`.
libarchive handles stay `!Send` (raw pointers), so each job's
`struct archive` cannot leave its thread, and conversion uses a per-thread
locale. A `const` block in `xc-core/src/lib.rs` fails the build if
`CancelToken`, `Progress`, `Warning`, `Format`, `Capabilities`, `Entry` or
`Filter` loses `Send + Sync`; the job, event, result and error types join
it as API-1, API-4 and API-5 add them.
`crates/xc-core/tests/concurrent_jobs.rs` starts 32 jobs at once across tar,
gz, bz2, xz, zst, ZIP and 7z; each creates, lists and extracts its own tree,
checks the restored bytes, and checks that its progress observer counted
exactly its own input. It passed ten runs in a row.

### API-3 — Per-job cancellation · P0 · M

**Why:** a Cancel button must stop exactly one job, quickly, and leave the disk
in a known state.

**Scope:** a `CancelToken` per job, checked wherever `check_interrupt()` is
called today, inside codec loops, libarchive callbacks and directory walks.
The RAR helper's child process is killed and reaped. The CLI maps SIGINT to
cancelling its single job.

**Done when:**

- Cancelling one job does not affect other running jobs.
- Measured cancel latency is at most 250 ms for every format and phase,
  including a 7z solid finalization and a 1 GB single-member xz read.
- A cancelled create publishes nothing and keeps any previous file. A
  cancelled extraction follows EXT-3. The result is `Cancelled`, never an
  error that reads like a failure.

**Progress (2026-12-06).** `xc_core::cancel` replaces the process-wide
`INTERRUPTED` flag. A `CancelToken` belongs to one job; `cancel::scope`
makes it current on the thread that runs the job, and every existing
`check_interrupt()` site (copy loops, progress readers and writers, tar,
sparse and codec loops, libarchive entry loops and write callbacks, walks,
the RAR helper poll) checks it. The engine starts no threads of its own, so
no signatures changed. The CLI's SIGINT handler cancels its one job's token.
A cancellation fails with `cancel::Cancelled`, which `cancel::is_cancelled`
recognizes; API-1 turns that into a `Cancelled` result.
`crates/xc-core/tests/cancel_latency.rs` cancels create at the start, every
phase (including ZIP and 7z finalization), and the first, middle and last
file and byte sample for tar, gz, bz2, xz, zst, ZIP and 7z, and extraction
at timed points. Worst cases were 48 ms and 13 ms on a heavily loaded
machine; a cancelled create always kept the previous archive and left no
temporary file, and a concurrent job completed unaffected. The 1 GiB
single-member xz read is an `#[ignore]`d test to run in release.
Dependencies build at `opt-level = 3` in the dev profile so the pure-Rust
bzip2 codec runs at release speed in tests. Remaining: a cancelled
extraction still leaves what it wrote (EXT-3).

### API-4 — Structured progress events · P0 · M

**Why:** the GUI draws its own progress, per job and in a queue, and needs
the same truthful counters the CLI uses.

**Scope:** an `Event` enum delivered over a bounded channel, coalesced so a
slow UI cannot stall the job. Variants: `Started`, `Scanning { found_entries,
found_bytes }`, `Totals { entries, bytes, exact }`, `EntryStarted { id, path,
size }`, `Bytes { input, output }`, `EntryFinished { id, outcome }`,
`Phase(Phase)`, `Warning(Diagnostic)`, `Question(Question)` (API-6), and a
terminal `Finished(JobResult)`. Throughput, ETA and provisional ratio are
computed by a shared helper so the CLI and GUI agree. The `indicatif` display
becomes one consumer of these events in `xc-cli`.

**Done when:**

- Existing PROG-1..3 guarantees hold as event-stream properties: totals are
  monotonic, nothing reports 100% before finalization, and solid or external
  encoders report phases rather than invented per-file bytes.
- A fake slow consumer can never block or slow a job by more than 1%.
- The event schema is documented with an example sequence for each operation.

**Progress (2026-12-06).** `xc_core::progress` now reports a typed `Event`
stream: `Totals`, `Phase(Phase)`, `EntryStarted`, `Bytes`, `EntryFinished`,
`Warning` and `Finished(Summary)`. Phases are a `Phase` enum, with the
CLI's English labels. `Observer` has one method, `event`; closures are
observers. `progress::channel()` is the non-blocking queue: byte events
replace each other, entry and byte events are dropped past 1024 waiting
(their counters are cumulative), and totals, phases, warnings and
`Finished` are never dropped. `progress::Meter` holds the rate, percent,
ETA and ratio arithmetic that used to live in the CLI; the `indicatif`
display in `xc-cli` is now an observer that feeds a `Meter`, and the
pseudo-terminal tests pass unchanged. `crates/xc-core/tests/progress_events.rs`
checks the PROG guarantees on complete and coalesced streams for tar, gz,
bz2, xz, zst, ZIP and 7z: exact unchanging totals, monotonic counters, entry
pairing, a finalizing phase after the last entry, and no invented 7z output
while it buffers. A consumer sleeping 2 ms per event costs a 2,000-file job
under 1% of its time. [docs/events.md](docs/events.md) documents the schema
and example sequences. Remaining: `Scanning` progress during the walk and
`Totals.entries` are not reported yet; list, extract and decompress gain
events with their API-1 jobs; `Question` arrives with API-6.

### API-5 — Typed errors and diagnostics · P0 · M

**Why:** each failure needs a different dialog. "Enter password", "This
archive is damaged, extract what can be read?", "Not enough space" and "File
is in use" cannot all be one string.

**Scope:** `xc_core::Error` with a stable `ErrorKind`: `NotAnArchive`,
`UnsupportedFormat`, `UnsupportedMethod { method }`, `PasswordRequired`,
`WrongPassword`, `Corrupt { entry, offset }`, `Truncated`,
`LimitExceeded { limit }`, `UnsafePath { entry }`, `Conflict`,
`Io { path, op, os_error }`, `NoSpace`, `PermissionDenied`, `HelperMissing`,
`Cancelled`. Each error carries the archive, member and filesystem path it
concerns, a stable code and parameters for translation, an English message,
and an optional suggested action. Non-fatal per-entry problems become
`Diagnostic`s in the result, not log lines.

**Done when:**

- No public function returns `anyhow::Error`.
- Every existing CLI error maps to a kind, and a table test pins the mapping.
- Malformed-input fixtures produce `Corrupt` or `Truncated`, never `Io` or a
  panic.
- The CLI's messages are unchanged except where they improve.

**Progress (2026-12-06).** Every public engine function returns
`xc_core::Result`. `xc_core::Error` carries an `ErrorKind` with a stable
`code()`, an optional `suggestion()`, the archive and member it concerns, and
the engine's English message chain, unchanged: the CLI prints the same words.
Beyond the kinds listed above, `SourceChanged`, `InvalidRequest`,
`HelperFailed` and `Other` (a bug when seen) exist. The kind comes from the
most specific cause: cancellation, then a kind the engine assigned, then the
operating-system error underneath. Decoders now tell errors reading their
input from errors about the data, and libarchive's own read failures from
problems with the archive, so damage is never reported as an I/O error. The
`xc` CLI runs on the engine's error type; `xct` keeps `anyhow` and reaches
its own error types through `xc_core::error::causes` and `unwrapped`. A
table test in `crates/xc-cli/src/main.rs` pins the kind and message of each
failure the `xc` commands report; `crates/xc-core/tests/malformed_input.rs`
truncates and corrupts tar, gz, bz2, xz, zst, ZIP and 7z archives and raw
streams and gets `Corrupt` or `Truncated` every time, and `NotAnArchive` for
empty, text and random input. [docs/errors.md](docs/errors.md) is the
consumer contract. Remaining: per-entry `Diagnostic`s in the result arrive
with API-1's job results (warnings are already typed events);
`PasswordRequired` and `WrongPassword` with API-6; offsets in `Corrupt` are
not filled in yet; errors raised inside `xct`'s own callbacks classify as
`Other`, which only `xct` sees.

### API-6 — Questions the engine asks the caller · P0 · M

**Why:** conflicts, passwords and risky actions need an answer from the user.
Today they are flags decided up front, or terminal prompts in `xct`.

**Scope:** `Question` events with an ID, a kind, and the information needed to
answer, and `JobHandle::answer(id, Answer)`.

- **Conflict:** existing versus incoming entry (size, mtime, kind). Answers:
  replace, skip, keep both (with the generated name), rename to a given name,
  replace if newer, or cancel. Each answer has a scope: this item, this
  directory, or the rest of the job.
- **Password:** archive or member, attempt number, and whether headers are
  encrypted. Answers: a password (zeroized after use) or skip.
- **Confirmation:** for policy-gated actions such as extracting a setuid file
  or following a symlink outside the selection.

Unanswered questions time out only if the caller asked for that. Non-interactive
callers set a policy up front, and the CLI uses this path.

**Done when:**

- A conflict raised after the destination changed is re-asked, not applied to
  the new state (the same revision rule as xsync G-07).
- "Apply to rest of job" never applies to a different conflict kind.
- Tests cover every answer, scope, timeout and cancellation while a question
  is pending.

**Progress (2026-12-06).** `xc_core::questions` defines `Question`s
(`Conflict`, `Password`, `Confirmation`) with an ID and what is needed to
answer them, and `Answer`s; `Event::Question` delivers them and
`JobHandle::answer` replies, refusing an answer that does not fit or a
question that is not waiting. `Extract` takes a `conflicts` policy instead
of `overwrite`: `fail`, `replace`, `skip`, `keep_both`, `replace_if_newer`
or `ask`. With `ask`, each conflict reports the existing and incoming kind,
size and modified time and the keep-both name, and takes replace, skip,
keep both, rename, replace if newer or cancel, for the item, its directory
or the rest of the job; a scoped answer applies only to conflicts of the
same kind, and a conflict whose file changed before the answer is asked
again. Renamed directories carry what is below them. Questions wait until
answered, cancelled, or a timeout the caller set with `Engine::start_with`
(then the entry is skipped). Skipped entries go to the result's `skipped`
list. Passwords travel as a `Secret` zeroed on drop. The `xc` CLI maps
`--overwrite` to the `replace` policy and its absence to `fail`, and
`tests/cli.rs` passes unchanged. `crates/xc-core/tests/questions.rs` and
the module's unit tests cover every answer, scope, the revision rule,
timeouts, cancellation while a question waits, every policy, and JSON.
Remaining: nothing asks for a password until ENC-1 reads encrypted
archives, and no policy-gated action asks for confirmation yet (EXT-7
decides which actions need it); conflict policies cover extraction only.

### API-7 — Job results and receipts · P1 · S

**Why:** the GUI shows a summary, keeps history and offers "show in folder" or
"retry failed".

**Scope:** `JobResult` with outcome (`Succeeded`, `Partial`, `Cancelled`,
`Failed`), counts and bytes in and out, final ratio, duration, the paths
written, skipped and failed entries with reasons, warnings, and the
capabilities that limited the result (for example "symlinks not stored in
RAR"). It is serializable.

**Done when:** a partial outcome is impossible to mistake for success, and a
retry request can be built from a result's failed entries.

**Progress (2026-12-06).** `JobHandle::wait` and `Engine::run` return a
serializable `JobResult`: a `Status` (`Succeeded`, `Partial`, `Cancelled`,
`Failed`), the `Outcome` or an `ErrorReport` (an error as data, which turns
back into an `Error` with the same kind, message and paths), entries done,
bytes in and out, ratio, duration, the paths written, skipped and failed
entries with their reasons, every warning, and `Limitation`s for metadata
the output format cannot keep (from the API-8 capabilities). Errors,
warnings and events now serialize too. `Extract` gained `members`, to
extract only some names and what is below them, and `keep_going`, which
records a member that cannot be written, reports `EntryOutcome::Failed`, and
goes on; damage, cancellation and a full disk still end the job. A partial
result's `succeeded()` is false and `into_outcome()` is an error, and
`JobResult::retry` builds the extraction of just the failed members (or the
whole request again after a failure). Create jobs now report an archive
found in its own inputs as a warning. `crates/xc-core/tests/job_results.rs`
covers success, partial extraction and its retry, failures, warnings and
JSON round trips. Remaining: `skipped` fills in with API-6's answers; read
jobs do not count bytes (BRW-2); only extraction can be partial.

### API-8 — Capability queries · P0 · S

**Why:** the GUI greys out options a format cannot do (encrypt a tar, edit a
solid 7z, set a level for RAR without a helper) instead of failing later.

**Scope:** extend `Capabilities` to cover create, list, extract, test, edit
and convert; encryption read and write; compression methods and level ranges;
metadata kept; solid mode; volumes; stream versus seekable access; and helper
availability (RARLAB found or not, with version). Make it queryable per format
and per opened archive.

**Done when:** every option the reference client (INT-1) offers is validated
against capabilities, and the docs' format matrix is generated from the same
data.

**Progress (2026-12-06).** `xc_core::capabilities` answers what a format can
do: `Format::support()` returns a serializable `Support` with an
`Availability` (available, not in this build with the feature named, helper
missing, not implemented with the story named, or unsupported) for create,
list, extract, test, edit, convert, encrypted reads and writes and volumes,
plus levels with their default and unit, the methods written, solid mode,
whether it reads from and writes to streams, the metadata kept, and the
helper with its path and version (`rar` is found on `PATH` and asked).
`capabilities::all()` covers every format; `capabilities::of_archive` and
the `Open` job's outcome answer for an archive on disk, and mark a format
that needs seeking unreadable from a pipe. `Request::validate`,
`Format::check_create` and `Filter::check_level` now take their ranges and
availability from the same data, with the same messages. The matrix in
[docs/formats.md](docs/formats.md#what-each-format-can-do) is generated by
`capabilities::markdown_matrix`, and `crates/xc-core/tests/capabilities.rs`
fails when it is stale and checks every format and level against
validation. Remaining: the reference client (INT-1) does not exist yet;
per-archive answers do not yet say whether the archive itself is encrypted
or solid (BRW-5, ENC-1).

### API-9 — Out-of-process worker · P1 · L

**Why:** libarchive is C code parsing hostile input. A crash, hang or memory
blow-up in a member decoder must not take down the GUI. This is also how the
xsync GUI already talks to `xs --app`.

**Scope:** `xc worker` (or `xc --app`) speaks newline-delimited JSON on stdin
and stdout: the API-1 requests, API-4 events, API-6 questions and API-7
results, versioned like `xsyncv4/docs/app-protocol.md`. `xc-core` offers a
client that makes a worker job look identical to an in-process job. Memory
and CPU limits are set on the child process where the OS allows.

**Done when:**

- The reference client runs every scenario both in process and through the
  worker with the same results.
- A deliberately crashing or hanging decoder becomes a typed
  `WorkerCrashed`/`TimedOut` error, and the GUI process survives.
- Protocol messages are version-checked on both sides.

**Progress (2026-12-06).** `xc worker` runs one job per process, speaking
newline-delimited JSON on stdin and stdout: `hello` with the protocol
version, `start` with an API-1 request, API-4 `event`s including API-6
questions, `answer` and `cancel` from the client, and the API-7 `result`
([docs/worker.md](docs/worker.md)). `xc_core::worker::serve` is the
worker's side, and `xc_core::worker::Worker` the client: its `start`,
`start_with` and `run` return the same `JobHandle` and `JobResult` as
`Engine`, so questions, cancellation and events work unchanged. `JobHandle`
gained `control()`, a cloneable `JobControl` for cancelling and answering
from another thread. Both sides check the protocol version. A worker that
exits without a result is `WorkerCrashed { exit_code, signal }`; one quiet
past `idle_timeout` while no question waits is killed and `TimedOut`; one
that ignores `cancel` for 2 s is killed. `Limits` sets `RLIMIT_AS` and
`RLIMIT_CPU` on the child, which runs in its own process group with its
stderr discarded. `crates/xc-cli/tests/worker.rs` runs every operation in
process and through the worker with the same results, and covers questions,
cancellation, a CPU-limit kill (`SIGXCPU`), a memory limit, a hang and both
version checks. Remaining: the reference client (INT-1) does not exist yet,
so the scenarios are the test's own; limits are Linux-only here (macOS
ignores `RLIMIT_AS`).

### API-10 — Public API documentation and stability · P1 · M

**Why:** the GUI is a second consumer that will pin and upgrade `xc-core`.

**Done when:**

- Every public item has rustdoc with an example; `#![deny(missing_docs)]` is on.
- `cargo semver-checks` runs in CI against the last tag.
- An integration guide covers threading, event ordering, questions, error to
  UX mapping, and cancellation guarantees.

**Progress (2026-12-06).** `xc-core` has `#![deny(missing_docs)]`, and CI
builds its rustdoc with `-D warnings` and runs its doctests (the main test
step's `--all-targets` skips them). The supported API is `job`, `questions`,
`capabilities`, `worker`, `progress`, `cancel`, `diagnostics`, `error`,
`archive::Format` and `codec::Filter`. The `entry`, `tarball` and `mutation`
modules and the remaining frontend helpers are `#[doc(hidden)]`, so they are
outside the docs and outside `cargo semver-checks`
([docs/api-stability.md](docs/api-stability.md), recorded in ADR 0005).
Each supported module has a runnable example, and `Format` has one of its
own. [docs/integration.md](docs/integration.md) covers threads, event order,
questions, error-to-message mapping and cancellation. A CI job runs
`cargo semver-checks` against the last `v*` tag. Remaining: not every item
has an example of its own, only every module; no `v*` tag exists yet, so
the semver job only prints a notice, and it has not run anywhere
(`cargo-semver-checks` is not installed here); no changelog exists yet for
the first release.

---

## E2 — Browsing archives

### BRW-1 — Rich entry metadata · P0 · M

**Why:** a pane shows more than name and size: packed size, ratio, method,
modified date, permissions, owner, encryption, and a checksum.

**Scope:** extend `Entry` with a stable `EntryId`, raw name bytes plus a
display name, packed (compressed) size where known, method, CRC32 or other
stored checksum, encrypted flag, uid, gid and owner names, atime, ctime and
birth time where stored, link target, sparse flag, per-member comment, and the
original order index. Fields the format lacks are `None`, never zero.

**Done when:** fixtures for every format assert each field it stores, and the
docs table lists which formats provide which fields.

**Progress (2026-12-06).** The new supported module `xc_core::browse`
reports entries as `EntryInfo`, not as the internal `entry::Entry`, which
stays the extractor's input. Every field the scope lists is there: `EntryId`
(also the original order), `raw_name` and display `name`, packed size,
`Method`, CRC-32, encryption, mode, ids and owner names, the four times,
link target, sparse and comment. Absent fields are `None`. ZIP is read by
xc itself from the central directory, ZIP64 and self-extractors included,
with the extended-timestamp, NTFS, Info-ZIP Unix and Unicode path extras.
tar comes from the existing reader, with PAX and GNU fields. 7z and RAR come
from libarchive headers, without reading member data. Fixtures for every
format pin the table in [docs/browsing.md](docs/browsing.md), in
`crates/xc-core/tests/browse.rs`. Remaining: 7z and RAR packed size,
method and CRC, which libarchive does not report; legacy ZIP name encodings
are BRW-6.

### BRW-2 — Archive index and random access · P0 · L

**Why:** browsing, previewing and selective extraction all need "open this
archive once, then jump to any member". Today every call is a full
sequential pass.

**Scope:** `Archive::open(path) -> ArchiveIndex` builds an index of entries
with their offsets: the central directory for ZIP, header and pack streams for
7z, libarchive headers for RAR, and a scan for tar with seekable member
offsets when uncompressed. Compressed tar (`tar.gz` and friends) needs one
full decode; record restart points where the codec allows (zstd frames,
bzip2 blocks, xz blocks) and otherwise document that member access means
decoding from the start. Optionally persist the index in a cache keyed by
path, size, mtime and inode, invalidated when any of them change.

**Done when:**

- Index building streams `Scanning` events and can be cancelled.
- Index memory is under 200 bytes per entry plus names, measured on a
  1,000,000-entry archive.
- Opening a cached index of an unchanged archive takes under 50 ms.
- Reading member N of a ZIP or uncompressed tar does not read the members
  before it.

**Progress (2026-12-06).** `ArchiveIndex` keeps one 128-byte record per
entry, with the header and data offsets of tar and ZIP members, and names in
an arena. `Engine::open` builds it on a thread with `Totals`, `Scanning`,
`Bytes` and `Finished` events, and `cancel()` ends it within 250 ms (tested
on a 20,000-member `.tar.gz`). `index.read(id)` reads a ZIP member from its
local header, and an uncompressed tar member from its data. A unit test
records every byte such a read touches: none lies before the member, and
the reads are one contiguous run. Sparse and compressed-tar members, 7z,
RAR and ZIP methods xc does not decode stream from a producer thread. Reads
check size and CRC-32, and fail with `SourceChanged` once the archive
changes. `IndexCache` saves indexes keyed by canonical path, size, mtime,
device and inode. Measured in `tests/index_memory.rs` with a counting
allocator: 128 bytes per entry plus names on a 1,000,000-entry ZIP (release
build, `--ignored`), and 30 ms to open its cached index. The default test
does 100,000 entries in a debug build in under 50 ms. Remaining: no
compressed-tar restart points. Reaching a member of a `.tar.gz` and the
like decodes the stream from its start, as the scope allows when this is
documented ([docs/browsing.md](docs/browsing.md)). The cache never evicts
old entries.

### BRW-3 — Directory tree model · P0 · M

**Why:** archives store a flat list, often without directory entries,
sometimes with duplicates or with both `a/b` and `./a/b`. A pane needs a
consistent tree.

**Scope:** a tree view over `ArchiveIndex`: synthesized implicit directories;
normalized `./` and duplicate separators; duplicate names shown as versions
(tar appends) with the last one marked effective; per-directory entry counts
and aggregated sizes; children listed with sort and filter applied; paging for
directories with very many children; and unsafe names (absolute, `..`,
control characters) flagged rather than hidden.

**Done when:**

- The tree is consistent for every malformed-path fixture.
- Listing one directory of a 1,000,000-entry archive does not walk the whole
  index.
- The GUI never has to resolve paths itself.

**Progress (2026-12-06).** `index.tree()` builds a `TreeView` on first use,
walking the index once. Components are normalized: `./`, repeated and
trailing slashes. Directories no entry names are made up and marked
`implicit`. A path stored more than once keeps every entry as `versions`,
and the last one is in effect. Absolute names sit below a node named `/`,
and `..` components are nodes of their own, so neither lands on a safe
path. They are flagged `unsafe_name`, as are control characters, and so is
everything below them. Every node carries child and entry counts, and
size and packed totals. `list(dir, options)` sorts by natural name, size,
time, kind or archive order, filters by substring, and pages with an offset
and a limit. Its cost depends only on that directory's size. `lookup(path)`
does a binary search per component. A unit test builds a 1,000,000-entry
tree and lists a three-entry directory in under a thousandth of the build
time. `tests/browse.rs` checks the tree's invariants on a ZIP and a tar of
malformed names. Remaining: the tree is rebuilt from scratch if names are
re-decoded (BRW-6).

### BRW-4 — Read and preview a single member · P0 · M

**Why:** preview, "open with", copy to clipboard and drag-out of one file all
start from reading one member.

**Scope:** `ArchiveIndex::read(entry) -> impl Read` (plus `Seek` where the
format stores the member uncompressed or in seekable frames), with limits and
cancellation. `extract_to_temp(entry)` returns a path in an engine-managed
temp directory that is cleaned up when its handle drops, for "open with".
Reading the first N KiB for thumbnails and type sniffing is cheap.

**Done when:**

- Previewing the first 64 KiB of a member in a 10 GB ZIP or uncompressed tar
  costs one seek.
- For solid 7z and compressed tar, the time to reach a member is reported up
  front so the GUI can warn.
- Temp files are removed on drop, on job cancel and at next start after a
  crash.

**Progress (2026-12-06).** `MemberReader` implements `Seek`. A stored member
seeks with a single positioned read. A decoded member seeks forward by
decoding, and fails with `Unsupported` going back. `index.preview(id, n)`
reads the first `n` bytes. A unit test records a 64 KiB preview of a stored
ZIP or tar member: one contiguous run, starting at the member. A 10 GB
sparse ZIP64 and tar preview and seek to the end in milliseconds.
`index.access(id)` reports the cost before reading: `Direct`,
`Decoded { packed }`, or `AfterOthers { before, exact }`. The last is exact
for compressed tar. For 7z and RAR it is an upper bound, because libarchive
does not expose solid blocks. `extract_to_temp(id, engine.temp_area())`
writes to a per-process session directory under `$XDG_RUNTIME_DIR/xc`.
Each session holds a `flock`. A copy is removed when its `TempMember`
drops, and at once on failure or cancel. The first copy a process makes
sweeps away unlocked sessions, which is what a crash leaves.

### BRW-5 — Archive information · P1 · S

**Why:** a Properties dialog and the status bar need the archive-level facts.

**Scope:** format and filter, solid or not, encrypted data and/or headers,
archive comment, volume count, entry count, total unpacked and packed bytes,
ratio, the creating program where recorded, and whether a test (VER-1) has
passed since the archive last changed.

**Done when:** `xc info` prints it and the reference client shows it, for
every format.

**Progress (2026-12-06).** `index.info()` returns an `ArchiveInfo`. It holds
the format and its display name, and whether the archive is solid. It
counts encrypted entries and says whether headers are encrypted. It has the
comment, the multi-volume flag, the self-extractor prefix, entry, file and
directory counts, unpacked and packed totals, the archive size and ratio,
and the creator. `xc info` prints it, and `--json` prints it as JSON.
Solidity is exact for tar and ZIP. RAR 4 and RAR 5 main headers are read
natively. For 7z, xc decodes the header block itself, LZMA or LZMA2,
through liblzma's raw decoder, and checks whether any folder holds more
than one file. Archive facts are part of the index cache, now format 2.
Tested for tar, tar.gz, tar.zst, ZIP, a self-extracting ZIP, 7z (solid and
single-file) and the three RAR fixtures, in the engine and through `xc
info`. Remaining: the tested state waits for VER-1, and the reference
client for INT-1.

### BRW-6 — Filename encodings · P1 · M

**Why:** ZIPs from Windows and older Japanese, Chinese and Russian systems
store names in CP437, OEM code pages or Shift-JIS without a UTF-8 flag.
Showing mojibake, or refusing to run without a UTF-8 locale (today's
behaviour), is not acceptable in a GUI.

**Scope:** remove the process-locale requirement by setting libarchive's
per-archive `hdrcharset` option. Detect the UTF-8 flag. Guess legacy
encodings with a confidence score, and let the caller override the encoding
per archive. Keep the raw name bytes for exact round trips.

**Done when:** fixtures for CP437, CP866, Shift-JIS, GBK and UTF-8-flagged
ZIPs list and extract with correct names under a `C` locale, and an override
re-renders names without reopening the file.

**Progress (2026-12-06).** `browse::Encoding` covers UTF-8, CP437 (its own
table), CP866, Shift-JIS and GBK (the last three through `encoding_rs`).
xc guesses the encoding from the names that are not valid UTF-8, by how
plausible each decoding looks. Signals are decode errors, rare characters,
JIS and GB 2312 levels from the bytes, and Latin mixed with Cyrillic in one
word. It reports a confidence. Every sample, and every single name, is
guessed right in unit tests.
`set_name_encoding` re-renders names, link targets, comments and the tree
from the stored bytes. A test deletes the archive before overriding. The
job path (`xc list`, `xc extract`) guesses from the central directory and
decodes ZIP names that libarchive passes on as bytes. CP437, CP866,
Shift-JIS, GBK and UTF-8-flagged fixtures list and extract correctly under
`LC_ALL=C`. Instead of libarchive's `hdrcharset`, which needs iconv
converters, xc decodes in Rust. libarchive still runs with a UTF-8 locale
on its own thread, so one must be installed. Remaining: job requests have
no encoding override yet, so extraction always uses the guess. Tar names
are guessed in the index but not in jobs.

### BRW-7 — Cheap archive detection · P1 · S

**Why:** a file manager badges archives, adds "Extract here" to context menus,
and decides whether double-click opens a folder view, for every file in a
listing.

**Scope:** `probe(path) -> Option<FormatInfo>` that reads at most 4 KiB plus
one seek for trailers (ZIP end of central directory, self-extracting ZIP
prefix). It distinguishes "archive", "compressed single file" and "disk
image", and exposes a MIME type and an icon hint.

**Done when:** probing 10,000 mixed files takes under 1 s and never reads past
the limit.

**Progress (2026-12-06).** `browse::probe(path) -> Option<FormatInfo>`
reads the first 4 KiB, plus one more 4 KiB block. That block is either the
file's end (ZIP end of central directory, self-extracting prefix, DMG and
VHD trailers) or the ISO 9660 and UDF descriptor at 32 KiB, when the start
looks like a system area. It reports archive, compressed or disk image,
with a name, MIME type, freedesktop icon name and the format or filter xc
opens it with. Compressed files are decoded from the 4 KiB at hand to find
a tar header. When a bzip2 or Zstandard block is too large for that, the
file name decides, and the result says so (`by_name`). A unit test records
at most two reads of at most 4 KiB each. 10,000 mixed files probe in
under 1 s in a debug build.

### BRW-8 — Nested archives · P2 · M

**Why:** users open a `.tar.gz` inside a `.zip`, or a `.zip` attached inside
another.

**Scope:** open a member as an archive by spooling it to an engine temp file
(or reading directly when the member is stored uncompressed), with nesting
depth and total-spool limits from EXT-4.

**Done when:** the reference client can browse three levels deep and
cancelling the outer job cleans up all spools.

**Progress (2026-12-06).** `index.open_member(id, area, options)` opens a
member as an `ArchiveIndex`. A stored member (`Access::Direct`) is read in
place through a `Window` onto the outer source. Any other member is
decoded into a spool in the engine's `TempArea`, owned by the inner index:
removed when it drops, and at once on failure or cancellation. The
outermost `OpenOptions::nesting(max_depth, max_spool)` sets the limits
(defaults 8 levels, 8 GiB), shared by the whole chain. Spool bytes are
counted as written, and exceeding a limit fails with `LimitExceeded`
naming it. Tested four levels deep (ZIP, stored tar, tar.gz, spooled ZIP),
with spools checked on drop, on failure, at both limits and on cancel.
Remaining: the limits move into EXT-4. The reference client (INT-1) does
not exist yet, so browsing three levels deep is shown by the engine tests.

---

## E3 — Selective and safe extraction

### EXT-1 — Extract a selection · P0 · M

**Why:** drag-and-drop extracts the user's selection, not the whole archive.
`xc extract` today takes no member arguments.

**Scope:** an extract request takes entry IDs, paths, glob patterns or
directory subtrees. Each selected item maps to a destination name, either
re-rooted at the selection's parent (drag-out) or keeping full paths. Hard
links whose target is outside the selection are materialized as copies.
Expose the same selection in `xc extract ARCHIVE [MEMBER…]`.

**Done when:** extracting one deep file, a subtree, a mixed selection and a
pattern each write exactly the expected set, and members outside the
selection are not decoded where the format allows skipping them.

### EXT-2 — Extraction plan and preflight · P0 · M

**Why:** before writing, the GUI shows "3 files will be replaced, 1.2 GB
needed, 40 GB free" and lets the user decide.

**Scope:** `plan(request) -> ExtractPlan` with no writes: total bytes and
entries, required free space versus what is available (counting temporary
staging), conflicts with their kinds, unsafe or skipped entries and why,
metadata that will not be restored, and the "smart destination" decision
(EXT-6). Executing a plan checks that the destination has not changed since
planning and asks again where it has.

**Done when:** the plan for every fixture matches what execution then does,
and a destination change between plan and run is detected.

### EXT-3 — Transactional extraction · P0 · L

**Why:** a cancelled or failed extraction should not leave half-written files
mixed with the user's own.

**Scope:** stage new files under a private temporary directory inside the
destination filesystem, publish each file or the whole job by rename, and
roll back on cancel or failure. Replaced files are backed up until the job
commits, reusing `entry/backup.rs`. The default for the GUI is all or
nothing per job; per-file publication is an explicit option for very large
extractions.

**Done when:** fault-injection tests (ENOSPC, EIO, cancel at every phase,
process kill) leave the destination either unchanged or fully extracted, plus
at most one clearly named staging directory that the next run cleans up.

### EXT-4 — Resource limits and archive-bomb defence · P0 · M

**Why:** a GUI opens whatever the user double-clicks. A 42 KB ZIP must not
fill the disk.

**Scope:** configurable limits with safe defaults for total expanded bytes,
expansion ratio, member count, single-member size, path length and depth,
nesting depth (BRW-8), temporary space, and decoder memory (LZMA dictionary,
bzip3 blocks). Streams enforce actual bytes even when headers lie. Today only
per-record caps exist (`MAX_EXTENSION`, `MAX_EXTENTS`, `MAX_PREFIX`).

**Done when:** quine, overlapping-file ZIP bombs, sparse-declaration bombs,
member floods and lying-header fixtures all stop with `LimitExceeded`, naming
the limit, before exceeding it by more than one buffer.

### EXT-5 — Conflict policies for GUI semantics · P0 · M

**Why:** the GUI's choices are replace, skip, keep both, rename and replace
if newer, asked per item or decided up front. The existing `Existing` modes
are GNU tar flags and crate-private.

**Scope:** a public `ConflictPolicy` (`Ask`, `Replace`, `Skip`, `KeepBoth`,
`ReplaceIfNewer`) built on the existing restore machinery, wired to API-6
questions. Directory-on-file and file-on-directory conflicts are explicit.
Keep-both names follow the platform convention ("name (2).txt"). Case and
Unicode-normalization collisions on macOS are detected as conflicts.

**Done when:** every policy and conflict kind has a test, including archives
with two members that collide on a case-insensitive destination.

### EXT-6 — Smart "Extract here" · P1 · S

**Why:** "Extract here" should never spray 300 files into the Downloads
folder.

**Scope:** if the archive has a single top-level directory, extract it as is;
otherwise create a folder named after the archive, adding a suffix if it
exists. The decision appears in EXT-2's plan.

**Done when:** the decision is tested for single-root, multi-root, a single
file and an empty archive.

### EXT-7 — Safe metadata defaults for desktop use · P1 · S

**Why:** a desktop extraction should not create device nodes or setuid
binaries, or chown to the archive's owner.

**Scope:** a `Desktop` restore profile: regular files, directories and
symlinks; permissions masked by umask with setuid, setgid and sticky bits
cleared; timestamps restored; ownership not restored; xattrs limited to
`user.*`; and links that point outside the extraction root refused or
reported. Profiles for faithful restore stay available.

**Done when:** each special-file and permission case has a test, and the
result reports what the profile dropped.

### EXT-8 — Mark downloaded content · P1 · S

**Why:** on macOS, files extracted from a quarantined download must carry the
quarantine flag, or Gatekeeper checks are bypassed.

**Scope:** when the archive has `com.apple.quarantine`, copy it to every
extracted file (macOS). Record the equivalent hook for Windows
Mark-of-the-Web under PLT-4.

**Done when:** a macOS test extracts from a quarantined archive and finds the
attribute on every file.

---

## E4 — Creating and editing archives

### CRT-1 — Create from a selection with explicit mappings · P0 · M

**Why:** the GUI compresses "these 5 items" from a pane, maybe with different
names inside the archive. Today `create` takes root paths only.

**Scope:** a create request takes a list of sources, each with its in-archive
name, plus exclude patterns, follow-symlinks, one-file-system, and options
validated against capabilities (format, level, method, solid, dictionary or
block size, threads). Writing to an existing path requires an explicit
overwrite decision (API-6).

**Done when:** literal mappings, renames, excludes and every capability
rejection are tested, for every writable format.

### CRT-2 — Compression presets · P1 · S

**Why:** most users pick "Fast", "Balanced", "Smallest" or "Store", not
"zstd level 19 with a 64 MiB window".

**Scope:** named presets mapped per format to level, method, solid and
thread settings, documented with their measured trade-offs from the existing
benchmarks.

**Done when:** each preset is valid for every format that supports
compression, and the CLI accepts `--preset`.

### CRT-3 — Multi-threaded compression · P1 · M

**Why:** a 12-core laptop compressing with one thread is the slowest part of
"Compress".

**Scope:** zstd multi-threaded frames (the `zstdmt` feature), liblzma's
multi-threaded encoder via `xz2::stream::MtStreamBuilder`, parallel gzip in
independent blocks, and libarchive's 7z and ZIP thread options where they
exist. A per-job thread budget is part of the request. Output stays valid for
single-threaded decoders.

**Done when:** xz and zstd creation scale to at least 6× on 8 cores at their
default levels with no change in decoder compatibility, and progress stays
truthful.

### CRT-4 — Add, replace, delete and rename members · P1 · L

**Why:** dropping a file onto an open archive, deleting a member, or renaming
one are basic archive-manager actions.

**Scope:**

- **ZIP:** append new members and rewrite the central directory. Rewriting
  copies unchanged members' compressed bytes without recompressing them.
- **Uncompressed tar:** reuse the mutation index (`src/mutation.rs`), which
  already keeps record spans intact.
- **Compressed tar, 7z, RAR:** rewrite to a new archive, copying unchanged
  data without recompressing where the format allows.

Every edit publishes atomically and keeps the original until success.

**Done when:** each operation round-trips on each writable format with
independent-tool verification, and a cancelled edit leaves the original
untouched.

### CRT-5 — Convert between formats · P1 · M

**Why:** "Convert to ZIP" or "Recompress as tar.zst" are common chores.

**Scope:** stream members from any readable archive into any writable one
without extracting to disk. Report metadata the target cannot hold (links in
RAR, owners in ZIP) before starting, via EXT-2-style planning.

**Done when:** every readable-to-writable pair converts the standard fixture
set and the result lists every loss.

### CRT-6 — Reproducible archives · P2 · S

**Why:** release archives and backups benefit from identical bytes for
identical inputs.

**Scope:** expose sorted traversal, a fixed mtime or clamp, numeric
normalized owners, and stable member order in the engine, all of which `xct`
already implements as flags.

**Done when:** two runs on the same tree produce byte-identical tar, tar.zst
and ZIP output.

### CRT-7 — Size and time estimate · P2 · M

**Why:** a Create dialog can show "about 1.2 GB, 40 s" before the user commits.

**Scope:** sample-compress a bounded subset of the inputs and extrapolate,
reporting a confidence range.

**Done when:** estimates fall within ±25% on the benchmark corpora.

---

## E5 — Integrity and verification

### VER-1 — Test an archive · P0 · M

**Why:** "Test archive" is a standard action, and the GUI needs it before
offering to delete originals or after a download.

**Scope:** decode every member (or a selection) and verify stored checksums
(CRC32, tar header checksums, codec checksums for xz, zstd and bzip2) without
writing anything. Per-entry results, events and limits apply. Expose
`xc test`.

**Done when:** every corruption fixture is detected and attributed to the
right member, and a clean test reads each byte once.

### VER-2 — Verify after create · P1 · S

**Why:** "Delete files after compressing" must only be offered after the
archive is known good.

**Scope:** an option on create and edit to re-read the published archive with
VER-1 and compare it with the source list before reporting success.

**Done when:** a corrupted write (fault-injected) is caught and the result is
`Failed`.

### VER-3 — Recover what is readable · P1 · M

**Why:** a damaged download should yield every intact file, not an error.

**Scope:** a "salvage" mode for extraction and test: skip corrupt members,
resynchronize on the next valid tar header or ZIP local header, and report
recovered and lost members.

**Done when:** truncated and bit-flipped fixtures of every format recover all
members before the damage, and those after it where the format allows.

### VER-4 — Member checksums · P2 · S

**Why:** "Properties → checksum" and comparing an archive against published
hashes.

**Scope:** compute CRC32, SHA-256 and BLAKE3 for selected members on demand
or during VER-1.

**Done when:** values match independent tools on the fixture set.

### VER-5 — Compare an archive with the filesystem · P2 · M

**Why:** "Is this backup still the same as my folder?"

**Scope:** generalize `xct --compare` to every format: missing, extra and
changed entries by size, mtime and optionally content.

**Done when:** the reference client shows a correct diff for each format.

---

## E6 — Encryption and protected archives

### ENC-1 — Read encrypted archives · P0 · L

**Why:** password-protected ZIP and 7z are everyday formats. Today any
encrypted member is rejected outright.

**Scope:** ZipCrypto (read only, labelled weak), WinZip AES-128/256 (AE-1,
AE-2), 7z AES-256 including encrypted headers, and RAR5 encryption where the
backend supports it (libarchive does not decrypt RAR; record the gap if no
licensed path exists). Passwords come only through API-6 questions or
in-memory request fields, never argv, environment or logs. Distinguish a
missing from a wrong password, retry without reopening, and decrypt nothing
to disk before a member is verified when the format makes that possible.

**Done when:** fixtures from 7-Zip, Info-ZIP, WinZip and Windows Explorer
open with the right password, give `WrongPassword` with a bad one, and leave
no plaintext behind after a failure.

### ENC-2 — Create encrypted archives · P1 · L

**Why:** "Compress with password" is expected of an archive manager.

**Scope:** ZIP with AES-256 (AE-2) and 7z with AES-256 plus optional header
encryption. Never write ZipCrypto. Choose the backend per FND-2 (libarchive
offers ZIP AES encryption; 7z encryption needs `sevenz-rust2` or another
backend).

**Done when:** 7-Zip, Info-ZIP and WinZip read the output with the password,
the password is not recoverable from memory dumps after the job (best
effort, zeroized buffers), and capabilities report encryption only where it
works.

### ENC-3 — Secret handling rules · P0 · S

**Why:** one leaked password in a log or crash report undoes the feature.

**Done when:** a `Secret` type with zeroize-on-drop and no `Debug` output is
the only way to pass passwords; tests scan events, errors, receipts and worker
protocol traffic for a known password and find none.

---

## E7 — Format coverage

### FMT-1 — Split and multi-volume archives · P1 · L

**Why:** downloads often arrive as `.zip.001`, `.z01`, `.7z.001` or
`.part1.rar`.

**Scope:** read all of those as one archive given any part, with a clear
error naming the missing volume. Create split ZIP and 7z at a chosen volume
size. Selecting any part in the GUI opens the set.

**Done when:** fixtures from 7-Zip, Info-ZIP and RARLAB read correctly, and
`xc` split output is read by 7-Zip.

### FMT-2 — Read-only formats via libarchive · P1 · M

**Why:** users expect an archive manager to open ISO images, `.deb` and
`.rpm` packages, `.cab`, `.cpio`, `.xar`/`.pkg`, `.lha`/`.lzh` and `.arj`.

**Scope:** enable these libarchive readers behind the same index, tree, test
and extract path, each with a capability row and an interoperability fixture.
They are read-only.

**Done when:** each format lists, tests and extracts its fixture through the
shared safety policy, and the format matrix shows it.

### FMT-3 — More codecs and ZIP methods · P1 · M

**Why:** modern ZIPs use zstd, xz or LZMA; others use Deflate64 or bzip2.
Raw `.lz4`, `.lz`, `.lzma` and `.br` files show up too.

**Scope:** read ZIP methods Deflate64, bzip2, LZMA, xz and zstd; read and
write `tar.lz4` and raw LZ4; read lzip and lzma; promote bzip3 from
experimental if it is stable. Each codec gets independent-tool fixtures.

**Done when:** each method and codec appears in the capability matrix with a
passing interoperability test.

### FMT-4 — Self-extracting archives (read only) · P2 · S

**Why:** an `.exe` that is really a ZIP or 7z should open as an archive.

**Scope:** detect an embedded ZIP or 7z after an executable stub and read it.
Creating SFX files stays out of scope.

**Done when:** 7-Zip and WinZip SFX fixtures list and extract.

---

## E8 — Platforms and packaging

### PLT-1 — macOS support · P0 · L

**Why:** the xsync GUI targets macOS and Linux; today xc is built and tested
on x86-64 Linux only.

**Scope:** build on macOS arm64 and x86-64. Gate the Linux tape, SCSI and
SELinux code behind cfg. Map xattrs, ACLs and BSD flags, handle resource
forks and AppleDouble (`._` files, `__MACOSX/`) when reading and writing ZIPs,
and treat case-insensitive, normalization-insensitive APFS correctly (EXT-5).
Add macOS CI.

**Done when:** the full engine test suite and the interoperability matrix
pass on macOS in CI, with macOS-only fixtures for AppleDouble and quarantine.

### PLT-2 — Vendor libarchive and codecs statically · P0 · M

**Why:** a GUI app bundle cannot depend on the user's libarchive version, its
codec build flags, or an installed locale.

**Scope:** build libarchive and its codec libraries (zlib, bzip2, liblzma,
zstd, lz4) from pinned, hash-checked sources and link them statically, as
xsyncv4 does for zstd, xxHash and ICU. Keep a `system-libarchive` feature for
distribution packagers.

**Done when:** `ldd`/`otool -L` on the release library shows only OS
libraries, and every format works on a clean machine with no development
packages.

### PLT-3 — Release artifacts for the GUI · P1 · S

**Why:** the GUI pins an engine version and may ship the worker binary.

**Scope:** tagged releases publish the `xc-core` crate (or a git tag the GUI
depends on), the `xc` and worker binaries for Linux and macOS (x86-64 and
arm64), checksums, and a changelog that calls out API and protocol changes.

**Done when:** the reference client builds against a tag and passes its suite
on all four targets.

### PLT-4 — Windows support · P2 · L

**Why:** the GUI's Windows release depends on it.

**Scope:** replace `std::os::unix` usage behind platform modules, handle
Windows paths, reserved names, ACLs and alternate data streams,
Mark-of-the-Web, long paths, and file locking. Add Windows CI.

**Done when:** the engine suite and interoperability matrix pass on Windows.

### PLT-5 — Locate the RAR helper · P2 · S

**Why:** RAR creation depends on a user-installed RARLAB `rar`. The GUI needs
to find it, show its version and licence state, and let the user point to it.

**Done when:** capabilities report the helper and its version, the request can
name an explicit path, and a missing helper is a typed `HelperMissing`.

---

## E9 — Quality and security for untrusted input

### SEC-1 — Fuzzing every reader · P0 · M

**Why:** the GUI turns "a file someone sent me" into engine input with one
double-click.

**Scope:** `cargo-fuzz` targets for format detection, tar headers, PAX, the
sparse parser, each codec, and the libarchive adapter for ZIP, 7z and RAR,
seeded from the fixture corpus. Run them nightly in CI with sanitizers; keep
crashers as regression fixtures.

**Done when:** each target has run 24 h without findings, or with every
finding fixed and kept as a fixture.

### SEC-2 — API-level property tests · P1 · M

**Why:** the CLI tests do not exercise the API the GUI will call.

**Scope:** `proptest` round trips for random trees (names, sizes, links,
modes) through create, index, read, selective extract, edit and convert for
every format, comparing with the capability contract.

**Done when:** the suite runs in CI under five minutes and covers every
format.

### SEC-3 — Interaction performance budgets · P1 · M

**Why:** responsiveness is what the GUI is judged on, and regressions creep
in silently.

**Scope:** benchmarks with CI thresholds for time to first entries, full
index, tree directory listing, member preview latency, cancel latency, and
memory per indexed entry, on small, 100,000-entry and 1,000,000-entry
archives.

**Done when:** the "GUI-ready" budgets above are enforced in CI.

---

## E10 — GUI integration contract

### INT-1 — Headless reference client · P0 · M

**Why:** before any GUI code exists, one program should prove that every
engine call the GUI needs works, end to end. This mirrors xsync's reference
client (`tools/app_client.py`).

**Scope:** `examples/reference-client` (Rust) that opens an archive, walks the
tree, previews a member, extracts a selection with conflict and password
questions answered by a script, creates and edits with progress, tests,
converts and cancels, in process and through the worker (API-9).

**Done when:** a scripted suite drives the client through each GUI user story
and asserts the resulting events, results and files.

### INT-2 — Integration guide and UX mapping · P1 · S

**Why:** the GUI team needs one document saying how to call the engine and
what to show for each outcome.

**Scope:** threading and job lifecycle, event ordering, question handling,
an error-kind to dialog table, capability-driven option enabling, temp-file
ownership, and the limits a GUI should expose in preferences.

**Done when:** the reference client follows the guide and the guide links to
its code for each section.

### INT-3 — Translatable messages · P1 · S

**Why:** the GUI may be localized; the engine should not need to be.

**Scope:** every error, warning, question and phase carries a stable message
ID and named parameters, with English text as a default. A catalog file lists
all IDs.

**Done when:** a test fails if a message is emitted without a cataloged ID.

### INT-4 — Replace the old xc in xsyncv4 · P1 · M

**Why:** xsyncv4 pins the older xc codebase as `third_party/xc` for disk-image
extraction and folder packing. Two engines means two sets of bugs, and the GUI
should use one.

**Scope:** point the submodule at this codebase's release (FND-1), adapt the
`xs` calls to the new CLI or engine, and run xsyncv4's image and pack tests.

**Done when:** xsyncv4 builds with `-DXSYNC_BUILD_XC=ON` against the new xc
and its image and archive tests pass.

---

## Delivery slices

GUI development starts after slices 1–3.

1. **Make it embeddable.** FND-1, FND-2, FND-3, API-1, API-2, API-3, API-4,
   API-5. The CLI is rebuilt on the job API with no behaviour change.
2. **Make it browsable and safe.** BRW-1, BRW-2, BRW-3, BRW-4, API-6, API-8,
   EXT-1, EXT-2, EXT-3, EXT-4, EXT-5, VER-1, CRT-1.
3. **Make it shippable for the GUI.** PLT-1, PLT-2, ENC-1, ENC-3, SEC-1,
   INT-1. **This is the GUI gate.**
4. **Full-featured v1, in parallel with early GUI work.** API-7, API-9,
   API-10, BRW-5, BRW-6, BRW-7, EXT-6, EXT-7, EXT-8, CRT-2, CRT-3, CRT-4,
   CRT-5, VER-2, VER-3, ENC-2, FMT-1, FMT-2, FMT-3, PLT-3, SEC-2, SEC-3,
   INT-2, INT-3, INT-4.
5. **Depth.** BRW-8, CRT-6, CRT-7, VER-4, VER-5, FMT-4, PLT-4, PLT-5.

| Priority | Stories | S | M | L |
|---|---:|---:|---:|---:|
| P0 (GUI gate) | 27 | 4 | 17 | 6 |
| P1 (v1) | 25 | 11 | 10 | 4 |
| P2 (depth) | 8 | 4 | 3 | 1 |

## Cross-cutting rules

- **The engine decides, the GUI asks.** Any behaviour that changes files
  (conflicts, overwrites, limits, metadata loss) is an engine policy or an
  engine question, never GUI logic.
- **One policy path for every format.** Selection, limits, conflicts, path
  safety and metadata policy are implemented once and used by tar, ZIP, 7z,
  RAR and the read-only formats.
- **Plan before write.** An operation that cannot describe its effects in a
  plan is not ready to change the filesystem.
- **Success means complete.** Partial results are explicit outcomes with the
  list of what was skipped, never a quiet success.
- **Capabilities, not surprises.** An unsupported method, encryption,
  metadata or edit is a capability error raised before work starts.
- **No output from the engine.** `xc-core` reports through events and
  results; only the CLI and `xct` own terminals.
- **Faults are tested.** Atomicity, rollback, cancellation and limits are
  proven with injected failures, not happy paths.
- **Untrusted by default.** Every archive is hostile until proven otherwise:
  limits on, confinement on, fuzzed readers, optional process isolation.
- **Measured, not assumed.** Performance claims in this backlog are targets
  until a benchmark in SEC-3 measures them.

## Explicit non-goals

- Building the GUI itself, its pane rendering, previews, thumbnails or
  keychain integration.
- Full GNU tar parity for `xct`; that stays in [plan.md](plan.md).
- Creating RAR archives without RARLAB, or bundling RARLAB.
- Creating self-extracting executables.
- Writing the read-only formats in FMT-2 (ISO, deb, rpm, cab, and so on).
- Disk-image formats (DMG, VHD, VMDK); `xs` handles raw disk images.
- Backup management (snapshots, retention, catalogs); that belongs to a
  backup product.
- Mounting archives as a filesystem (FUSE, File Provider).
