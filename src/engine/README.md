# Reentrancy audit — can two engine jobs run at once?

**Verdict: no. Serialise engine jobs at one at a time until the four items
marked *serialise* below are fixed.**

E1-S11. Read by E5-S1, which clamps xebra's job concurrency, and by E15-S2,
which is the story that lifts it.

The engine is *thread-safe* in the sense that nothing here is unsound: every
shared item is an atomic, a mutex, or a thread-local. What it is not yet is
*independent*: several of these globals describe "the job", singular, and a
second concurrent job would overwrite the first one's answer. The failures that
would produce are wrong messages, wrong destinations and cross-cancellation —
not memory unsafety, which is why this is a design limit rather than a bug.

Where this audit says a job "runs on one thread", it means the thread that
called `engine::create` / `extract` / `test`; the codec worker pools underneath
(zstd's `nbWorkers`, xz's `MtStreamBuilder`, `sevenz_pool::BlockPool`) are
internal to a single job and are not what this is about.

---

## Safe for concurrent jobs

| Item | Where | Why it is safe |
|---|---|---|
| `CancelToken` | `interrupt.rs` | One `Arc<AtomicBool>` per job, created by the caller. Nothing shares it between jobs. |
| `JOB_CANCEL` | `archive/mod.rs` | A thread-local holding *this thread's* job token, installed by `CancelScope`. It is what makes every existing `was_interrupted()` call site a per-job check. Nested scopes restore the previous token on drop. |
| `LIVE_CANCELS` | `archive/mod.rs` | A mutex-guarded list of the tokens of every running job, read only by the SIGINT handler. Ctrl-C means "stop everything in this process", so tripping all of them is the intent rather than a leak between jobs. |
| `EMBEDDED` | `archive/mod.rs` | Write-once, never cleared. A process either is a library host or is the `xc` binary; it does not alternate. |
| `HANDLER` (`Once`) | `archive/mod.rs` | Installs the ctrlc handler exactly once. Idempotent by construction and safe to reach from any number of jobs. |
| `Progress` / `CompressionState` | `progress.rs` | Wholly owned by one job: constructed inside the writer, dropped when it returns. Two jobs have two of them. The only global it touches is `interrupt::attach_bar`, which the engine never reaches (a sink-mode `Progress` holds a hidden bar and does not register it). |
| `Counter`, `count_in_background` | `progress.rs` | One counter per `Progress`, cancelled by `Progress::drop`. The walk thread holds an `Arc` and touches nothing else. |
| `BENCH_ACTIVE` | `archive/mod.rs` | Set only by `xc bench`, which the engine never calls. Would need revisiting if `bench` ever became an engine operation. |
| Codec `env` reads (`XC_BUF_SIZE`, `XC_XZ_BLOCK_SIZE`, `TERM`, `NO_COLOR`) | `plan.rs`, `codec/xz.rs`, `progress.rs` | Reads only, of variables xc never sets. Concurrent `getenv` is safe; the hazard would be a concurrent `setenv`, and xc makes none. **Tests must not `set_var` either** — the Rust 2024 `unsafe` on `set_var` is the same warning. |
| `sanitize`, `junk`, `format`, `profile`, `selection` | throughout | Pure functions over their arguments. `profile::resolve` is documented as consulting no host state at all. |
| Temp-file naming | `archive/mod.rs`, `archive/volume.rs` | `DEST.xc-tmp-<pid>` and `DEST.xc-tmp-volume-<pid>-<n>` are per-destination, so two jobs collide only if they were given the same destination — which is a caller error, not a reentrancy one. |

---

## Serialise until fixed

### 1. `INTERRUPTED` — `archive/mod.rs`

A single process-wide `AtomicBool`, consulted by `was_interrupted()` and
therefore by every stop check in the writers and readers. Once set, **every**
job in the process sees it, and `clear_interrupted()` is likewise all-or-nothing.

Mitigated, not fixed: in embedded mode the SIGINT handler no longer sets it —
it trips the live cancel tokens instead — so a Ctrl-C in a host cancels the
running jobs without poisoning later ones. But anything else that sets the flag
(the CLI path, `bench`) is still global.

*To fix:* move the flag into the same thread-local slot the cancel token uses,
leaving `INTERRUPTED` as the CLI's own.

### 2. `Job::enter_directory` → `set_current_dir` — `plan.rs`

The working directory is per **process**, not per thread. `-C` changes it, and
an `APPLIED` mutex makes the change idempotent for the passes within one job —
which is precisely a "there is one job" assumption. Two concurrent jobs with
different `-C` values would resolve each other's relative paths.

The engine never triggers this: `Job::create` / `extract` / `list` / `test`
leave `directory` at `None`, and engine callers are documented as passing
absolute paths. But `archive::create` and `extract_measured` still *call*
`enter_directory`, so the hazard is one field away.

Worse, `set_current_dir` interacts with the read side even without `-C`:
`archive/extract.rs` and `archive/info.rs` call `std::env::current_dir()` to
build the validation root. A concurrent job that changed the working directory
would change what a *different* job validates against.

*To fix:* make the engine path assert `directory.is_none()`, and thread an
explicit root through `MemberValidator` instead of reading `current_dir`.

### 3. The interrupt registration — `interrupt.rs`

`CURRENT`, `ENTRIES`, `TOTAL`, `PHASE`, `VERDICT`, `STAMP_MS`, `COMMIT_WARNED`
and `REPORTED` are all "the current job", singular. `register()` resets them,
`note_entry()` increments a shared counter, and `mark_written()` /
`mark_splitting_volumes()` / `mark_split()` / `mark_removing_sources()` move a
single shared phase. Two concurrent jobs would produce one interleaved,
meaningless account of what an interrupt left behind.

The engine does not call `register()`, so nothing reads these in a host — but
`archive::create` calls `mark_*` unconditionally, and `extract` calls
`note_entry()`, so they are being written even when nobody is reading.

*To fix:* make the registration a value the job owns, reached through the same
thread-local the cancel token uses. Then the CLI's single registration is just
the one-job case of the general one.

### 4. `CURRENT_TEMP` and `TRANSACTION_COMMITTING` — `archive/mod.rs`

`CURRENT_TEMP` is one slot naming the temporary the SIGINT handler should
remove. `TempGuard::new` overwrites it and `commit()`/`drop()` clear it — so
with two jobs, the second guard's registration replaces the first's, and a
Ctrl-C would remove one job's temporary and leave the other's. Worse, the first
guard's `drop` clears the slot only if it still names its own path, which is
correct, but the *handler* would then have nothing to remove for the job that
lost the race.

`TRANSACTION_COMMITTING` has the same shape: a single flag telling the handler
"a commit is in progress", which two concurrent extracts would set and clear
under each other. The handler's `AbandonedCommit` verdict would then name the
wrong job.

Neither leaks data or corrupts an archive — every `TempGuard` still removes its
own temporary on drop, and every transaction still rolls itself back — but the
*interrupt reporting* would be wrong, and under the CLI's `exit(130)` the
un-removed temporary would survive.

*To fix:* make `CURRENT_TEMP` a set rather than a slot, and make
`TRANSACTION_COMMITTING` a count rather than a flag.

---

## What this means for a host today

* Run **one** engine job at a time. `engine::create`, `extract` and `test` are
  each safe on a worker thread; two of them at once are not.
* `info`, `list`, `capabilities`, `estimate` and `volume_plan` are read-only or
  pure and *may* run beside a job — with one caveat: `list` and `info` on a tar
  read `current_dir()` for their validation root, so they must not race
  anything that changes the working directory. Nothing in the engine does.
* A Ctrl-C reaching a host process cancels every running engine job and does not
  exit. That is `EMBEDDED`, armed by the first engine call.
