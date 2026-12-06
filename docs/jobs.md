# Jobs

`xc_core::job` is how a frontend asks the engine to do something. The `xc`
CLI is built on it. This page is the contract for consumers; the threading
model is [ADR 0004](adr/0004-threads-not-async.md).

## Requests

A `Request` is plain data, one variant per operation, tagged by `op` in JSON
so a GUI can persist its queue or hand a job to a worker process:

```json
{"op": "extract", "archive": "photos.zip", "destination": "photos", "overwrite": false}
```

| Request | Does | Outcome |
|---|---|---|
| `Open { archive }` | Identifies the format from the content, and what can be done with it. | `Opened { format, seekable, support }` |
| `List { archive, print_names }` | Reads every member's metadata. `print_names` also streams names to standard output, as `xc list` does. | `Listed { members }` |
| `Extract { archive, destination, conflicts, strip_components, members, keep_going }` | Extracts into `destination`, creating it. `conflicts` says what to do about existing files ([questions](#questions)); `members` limits it to those names and what is below them; `keep_going` records failed members and goes on. | `Extracted { entries }` |
| `Create { archive, sources, format, level, overwrite }` | Creates an archive; `format` defaults to the one the name implies. | `Created { format }` |
| `Test { archive }` | Reads every member and checks every checksum, writing nothing. | `Tested { entries }` |
| `Convert { archive, output, format, level, overwrite }` | Rewrites an archive in another format. | `Converted { format, entries }` |
| `Compress { input, output, format, level, overwrite }` | Compresses one stream. | `Compressed { format }` |
| `Decompress { input, output, overwrite }` | Decompresses one stream, detecting the codec. | `Decompressed { format }` |
| `Edit { archive, add, remove }` | Not implemented yet (CRT-4): refused with `UnsupportedFormat`. | — |

Options a request leaves out take their defaults: `false`, `0` or none. An
input path of `-` is standard input. An output path of `-`, and
`print_names`, write to standard output, which only `job::run` callers
provide: the engine never writes to the process's own standard output.

`Convert` currently extracts into a temporary directory and creates the new
archive from it, so the result gains entries for parent directories the
original only implied, and keeps what extraction restores (CRT-5 will stream
between formats).

## Validation

`Request::validate` checks a request without touching the filesystem: the
format can be determined, the level suits it, this build includes it, and
there is something to archive. `Engine::start` validates first, so an
invalid request fails with `InvalidRequest` (or `UnsupportedFormat` for a
compiled-out format) and starts nothing. It also refuses, with
`InvalidRequest`, a request that would write to standard output
(`Request::writes_stdout`).

## Capabilities

Before offering an option, ask what the format can do here:

```rust
use xc_core::archive::Format;
use xc_core::capabilities;

let rar = Format::Rar.support();
if !rar.create.is_available() {
    // Grey out "Create RAR"; rar.create says why: not in this build,
    // the `rar` helper missing (rar.helper), or not implemented yet.
}
let levels = Format::Zip.support().levels; // Some(0..=9, default 6)
let opened = capabilities::of_archive("photos.zip".as_ref())?;
```

`Support` covers create, list, extract, test, edit and convert; encrypted
reads and writes; volumes; levels and their default; the methods written;
solid mode; whether the format can be read from or written to a stream; the
metadata kept; and the helper program, with its path and version.
`capabilities::all()` lists every format. `of_archive` (and the `Open`
request's outcome) identifies an archive from its contents and marks it
unreadable when its format needs seeking and it is on a pipe.

`Request::validate` checks levels and availability against the same data,
and the [format matrix](formats.md#what-each-format-can-do) is generated
from it. Validation does not look for helper programs, so a missing `rar`
fails when the job starts, with `HelperMissing`; `Format::support()` looks
for it.

## Running a job

```rust
use xc_core::job::{Engine, Extract, Request, Status};
use xc_core::progress::Event;
use xc_core::questions::{Answer, OnConflict, Resolution, Scope};

let engine = Engine::new();
let request = Request::Extract(Extract {
    archive: "photos.zip".into(),
    destination: "photos".into(),
    conflicts: OnConflict::Ask, // ask about each existing file
    strip_components: 0,
    members: vec![],  // everything
    keep_going: true, // record failed members and go on
});
let job = engine.start(request.clone())?;
// On a UI thread, poll without blocking:
while let Some(event) = job.events().try_recv() {
    // update the display, or show a question:
    if let Event::Question(question) = event {
        // ... later, when the user picks:
        job.answer(question.id, Answer::Conflict {
            resolution: Resolution::KeepBoth,
            scope: Scope::Directory,
        })?;
    }
}
// Cancel button: job.cancel();
let result = job.wait();
match result.status {
    Status::Succeeded => {}
    Status::Partial => {
        // Offer "retry failed": result.retry(&request)
    }
    Status::Cancelled | Status::Failed => {
        // result.error says why
    }
}
```

- Each job runs on its own thread with its own `CancelToken`. `cancel()`
  stops it within 250 ms; its result's status is then `Cancelled`.
- `events()` is the job's [event stream](events.md). Reading it is
  optional; a job never waits for its reader. Engine warnings arrive there as
  `Event::Warning`, and are kept in the result.
- `wait()` returns the job's `JobResult` (below). `into_outcome()` turns it
  into a `Result<Outcome>`, which is an error for anything but success.
- `Engine::run` is `start` followed by `wait`; a request that cannot start
  gives a `Failed` result.

To run a job in a separate process, so that a crash or hang in a decoder
cannot reach the GUI, use `xc_core::worker::Worker::new(path_to_xc)` in place
of `Engine`: `start`, `start_with` and `run` behave the same, and return the
same handle and result ([worker protocol](worker.md)).

To run a request on the current thread instead, as the CLI does, call
`job::run(&request, Some(&mut stdout), &progress)` inside `cancel::scope`,
with your own `Progress` observer and, as a `job::Stdout`, the writer a path
of `-` should reach. Pass `None` to refuse such requests. `job::run` returns
`Result<Outcome>`; a partial job is an error there.

## Questions

Some decisions are the user's. A job started with `Engine::start` asks by
sending `Event::Question(Question { id, kind })` and waits for
`JobHandle::answer(id, answer)`:

| Question | Carries | Answers |
|---|---|---|
| `Conflict` | The destination-relative `path`; `existing` and `incoming` (kind, size, modified time); `keep_both_name`, the name "keep both" would use. | `Answer::Conflict { resolution, scope }` with `replace`, `skip`, `keep_both`, `rename { name }`, `replace_if_newer` or `cancel`; scope `item`, `directory` or `job`. |
| `Password` | The archive, the member (none when headers are encrypted), the attempt number. | `Answer::Password { password }` or `Answer::Skip`. No format asks yet (ENC-1). |
| `Confirmation` | The action, such as keeping a setuid bit, its path and an English message. | `Answer::Confirm { yes }`. Nothing asks yet. |

The rules:

- An answer must fit its question; one that does not, or one for a question
  that is not waiting, fails with `InvalidRequest` and the question stays.
  A rename names one file in the same directory and answers only its item.
- A scoped answer settles later conflicts of the same kind only: replacing
  file over file for the rest of the job does not decide a directory
  arriving where a file is. `directory` reaches conflicts in the same
  destination directory. The latest matching answer wins.
- An answer is about what the question described. If the existing file
  changed before the answer arrived, the job asks again about what is
  there now; if it is gone, there is no conflict.
- "Keep both" and "rename" write the entry under the new name; what is below
  a renamed directory follows it.
- `cancel()` while a question waits ends the job as `Cancelled` within
  250 ms. A dropped handle, or one in `wait()`, can no longer answer, so a
  job that asks then ends as cancelled.
- Questions wait until answered, unless `Engine::start_with(request,
  questions::Options { timeout })` sets a timeout; then the job takes the
  safe default: it skips the entry, or refuses the action.

A caller that cannot answer sets a policy instead: `conflicts` is `fail`
(the default: the existing file is an error), `replace`, `skip`,
`keep_both`, `replace_if_newer`, or `ask`. The `xc` CLI uses `replace` for
`--overwrite` and `fail` otherwise. `Engine::run` and `job::run` cannot
answer, so they refuse `ask` with `InvalidRequest`. Skipped entries appear
in the result's `skipped` list, with `EntryOutcome::Skipped` in the events.

Passwords travel as `questions::Secret`, whose bytes are overwritten when it
is dropped and which `Debug` does not show.

## Results

`JobResult` is plain data that serializes to JSON, for a summary, a history
list, "show in folder" or "retry failed":

| Field | Meaning |
|---|---|
| `status` | `succeeded`, `partial`, `cancelled` or `failed`. |
| `outcome` | What the job did (`Outcome`); present for `succeeded` and `partial`. |
| `error` | Why it failed or stopped, as an `ErrorReport` ([errors](errors.md#reports)); present for `cancelled` and `failed`. |
| `entries` | Entries done: files archived, members read or extracted. Failed entries are not counted. |
| `bytes_in`, `bytes_out`, `ratio` | Payload read, archive or stream written, and `bytes_out / bytes_in`. Jobs that read an archive's members do not count bytes yet. |
| `duration` | Wall time of the job. |
| `written` | The archive or stream the job published, or the directory it extracted into. Standard output is not listed. |
| `skipped` | Entries left out by choice, with the reason. |
| `failed` | Entries that failed while the job went on, each with an `ErrorReport`. |
| `warnings` | Every warning the job reported. |
| `limitations` | Metadata the output format could not keep, such as `{"limitation": "not_stored", "attribute": "owner", "format": "zip"}`. |

A partial result cannot pass for success: its status is `partial`,
`succeeded()` is false, and `into_outcome()` is an error of the first failed
entry's kind, "N entries could not be processed; the first, …".

Only `Extract` with `keep_going` can end partial today: a member that cannot
be written (an existing file, a permission problem, an unsafe path) is
recorded and the job goes on. Damage to the archive, cancellation and a full
disk still end the job. `result.retry(&request)` builds the request that
does what is left: for a partial extraction, the same extraction limited to
the failed `members`; after a failure or cancellation, the request again;
after success, nothing.
