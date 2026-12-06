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
| `Open { archive }` | Identifies the format from the content. | `Opened { format }` |
| `List { archive, print_names }` | Reads every member's metadata. `print_names` also streams names to standard output, as `xc list` does. | `Listed { members }` |
| `Extract { archive, destination, overwrite, strip_components }` | Extracts into `destination`, creating it. | `Extracted { entries }` |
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
use xc_core::job::{Engine, Extract, Request};

let engine = Engine::new();
let job = engine.start(Request::Extract(Extract {
    archive: "photos.zip".into(),
    destination: "photos".into(),
    overwrite: false,
    strip_components: 0,
}))?;
// On a UI thread, poll without blocking:
while let Some(event) = job.events().try_recv() {
    // update the display
}
// Cancel button: job.cancel();
let outcome = job.wait()?;
```

- Each job runs on its own thread with its own `CancelToken`. `cancel()`
  stops it within 250 ms; `wait()` then returns an error of kind
  `Cancelled`.
- `events()` is the job's [event stream](events.md). Reading it is
  optional; a job never waits for its reader. Engine warnings arrive there as
  `Event::Warning`.
- `wait()` returns the `Outcome` or the [error](errors.md). API-7 extends
  the outcome into a full result with counts, timings and per-entry
  failures.
- `Engine::run` is `start` followed by `wait`.

To run a request on the current thread instead, as the CLI does, call
`job::run(&request, Some(&mut stdout), &progress)` inside `cancel::scope`,
with your own `Progress` observer and, as a `job::Stdout`, the writer a path
of `-` should reach. Pass `None` to refuse such requests.
