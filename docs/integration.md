# Embedding xc-core

This guide is for an application, such as the GUI, that runs archive jobs
through `xc-core`. It covers threads, the order of events, questions, how to
turn errors into messages, and what cancellation guarantees. The reference
for each type is its rustdoc (`cargo doc -p xc-core --open`). Each module
there has a runnable example. Which items you may depend on is set out in the
[API stability policy](api-stability.md).

## The shape of a job

1. Build a `job::Request`: one plain struct per operation, which serializes
   to JSON ([jobs](jobs.md#requests)).
2. Before you offer an option, ask what the format supports with
   `Format::support()` or `capabilities::of_archive(path)`. The engine
   validates requests against the same data, so an option you offer is one
   the engine accepts.
3. Start it with `Engine::start`, or with `Worker::start` to run it in an
   `xc worker` process ([worker protocol](worker.md)). Both return a
   `JobHandle`.
4. Read events from `handle.events()`, answer any questions, and offer a
   cancel button that calls `handle.cancel()`.
5. `handle.wait()` returns a `JobResult` with the status, the outcome or
   error, the counts, and the entries that failed or were skipped.

## Threads

- Each job started with `Engine::start` runs on its own thread, with its own
  cancellation token and warning handler. Jobs never share state, so you can
  run as many as you like at once.
- `Engine`, `JobHandle`, `JobControl`, `Request`, `JobResult`, `Question` and
  `Answer` are `Send + Sync`. A build fails if any of them loses that.
  Keep the handle wherever you like. A `JobControl` (from
  `handle.control()`) is a cheap clone that can only cancel and answer. Give
  it to UI code that should not be able to wait.
- `events()` never blocks the job: the queue drops surplus entry and byte
  events while a slow reader catches up ([delivery](events.md#delivery)).
  On a UI thread, drain it with `try_recv()` on each frame or timer tick. On
  a dedicated thread, block with `recv()`. Both return `None` once the job
  has ended and the queue is empty.
- `wait()` blocks until the job ends, so call it on a background thread or
  once `is_finished()` is true. It consumes the handle: after `wait()` no
  one can answer a question, and a job that then asks ends as cancelled.
- The engine never writes to the terminal, installs no signal handler and
  never exits the process. A test in the workspace enforces this.
- To run a job on your own thread, as the CLI does, call `job::run` inside
  `cancel::scope` and `diagnostics::scope`. `job::run` cannot answer
  questions.

## Events, in order

Every job's stream follows the same rules. They are checked as properties in
`crates/xc-core/tests/progress_events.rs` and described fully in
[events](events.md):

- `Totals` comes first and never changes.
- Each `EntryStarted` is followed by its `EntryFinished`, which says
  whether the entry was done, failed or skipped, before the next entry
  starts. A slow reader may miss some of these events, but the ones it
  gets arrive in order.
- `Bytes` counters only grow. Because they are cumulative, a dropped one
  loses nothing.
- `Phase` events mark stages such as `FinalizingArchive`. When all input
  has been read, the job is not done yet. Show "finalizing", not 100 %.
- `Warning` and `Question` events are never dropped.
- `Finished` comes last and carries the final counts. After it, `recv()`
  returns `None`.

Use `progress::Meter` to turn events into percent, rate, ratio and ETA. It
does the same arithmetic as the CLI's progress bars.

## Questions

A job asks only when its request says `conflicts: OnConflict::Ask`, and only
when it was started with `Engine::start` or `Worker::start`. Otherwise the
policy in the request decides, and nothing is asked.

- A question arrives as `Event::Question`. Show it, and when the user picks,
  call `answer(question.id, answer)`. The job waits for you and reports no
  progress meanwhile.
- If an answer does not fit the question, the call fails with
  `InvalidRequest` and the question stays open. This happens with the wrong
  answer type, a rename that is not a single file name, or a scoped rename.
  Show the error and ask again.
- An answer with scope `directory` or `job` also settles later conflicts of
  the same kind. A "do this for all" checkbox maps to `Scope::Job`.
- If the file in question changes while the user decides, the job asks
  again about what is there now.
- To give up on a user who has walked away, start with
  `start_with(request, Options { timeout: Some(..) })`. When the time runs
  out, the job takes the safe default: it skips the entry and keeps the
  existing file.

The full table of questions and answers is in [jobs](jobs.md#questions).

## From errors to messages

A failed job's `JobResult.error` is an `ErrorReport`: a `kind` to match on,
an English `message` with its context, an optional English `suggestion`, and
the `archive` and `member` it concerns. `kind.code()` is a stable string
for logs and translation tables. The full list is in [errors](errors.md).

| Kind | What the user sees |
|---|---|
| `PasswordRequired`, `WrongPassword` | Ask for the password and retry. |
| `NotAnArchive`, `UnsupportedFormat`, `UnsupportedMethod` | "xc can't open this file", with the format or method. |
| `Corrupt`, `Truncated` | "The archive is damaged", and offer to extract what can be read (`keep_going`). |
| `LimitExceeded` | The archive asks for more than the engine allows: a possible zip bomb. |
| `UnsafePath` | A member would land outside the destination; it was refused. |
| `Conflict` | The destination exists. Offer to replace it, or ask about conflicts. |
| `SourceChanged` | A file changed while it was archived; offer to retry. |
| `NoSpace`, `PermissionDenied`, `Io` | The operating system's reason, with the path. |
| `HelperMissing`, `HelperFailed` | A program such as `rar` is not installed, or failed; show its message. |
| `WorkerCrashed`, `TimedOut` | The worker process died or stopped responding; offer to retry. |
| `Cancelled` | Nothing to report. The user asked for it. |
| `InvalidRequest` | A bug in the caller. Log it, and show the message. |

A `partial` result is not a failure. Some entries are in `failed`, each with
its own report. Show the count, and offer "retry failed" with
`result.retry(&request)`.

## Cancellation guarantees

- `cancel()` ends a job within 250 ms, including while a question waits.
  Its result's status is then `cancelled`. A worker that does not stop
  within 2 seconds is killed.
- Cancellation is checked between bounded units of work: buffer copies,
  archive entries, codec blocks, directory entries and helper polls.
  Cancelling one job never affects another.
- An archive or stream written to a named file is published atomically,
  through a temporary file in the same directory. A cancelled or failed
  create, convert or compress leaves no output, and any file that was
  already there is left alone.
- A cancelled extraction keeps the members it had finished. The member being
  written is removed, so no half-written file is left under its name. If
  that member was replacing an existing file, the existing file is already
  gone.
- Output written to a stream you own, such as standard output, cannot be
  taken back.
- A job you stop caring about should still be cancelled. Dropping its
  handle does not stop it, unless the job then asks a question.
