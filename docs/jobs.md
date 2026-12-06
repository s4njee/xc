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
| `Extract { archive, destination, overwrite, strip_components, members, keep_going }` | Extracts into `destination`, creating it. `members` limits it to those names and what is below them; `keep_going` records failed members and goes on. | `Extracted { entries }` |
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

let engine = Engine::new();
let request = Request::Extract(Extract {
    archive: "photos.zip".into(),
    destination: "photos".into(),
    overwrite: false,
    strip_components: 0,
    members: vec![],  // everything
    keep_going: true, // record failed members and go on
});
let job = engine.start(request.clone())?;
// On a UI thread, poll without blocking:
while let Some(event) = job.events().try_recv() {
    // update the display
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

To run a request on the current thread instead, as the CLI does, call
`job::run(&request, Some(&mut stdout), &progress)` inside `cancel::scope`,
with your own `Progress` observer and, as a `job::Stdout`, the writer a path
of `-` should reach. Pass `None` to refuse such requests. `job::run` returns
`Result<Outcome>`; a partial job is an error there.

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
