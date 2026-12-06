# xc-core API stability

This policy says what an application that embeds `xc-core` can rely on
across releases. It completes [ADR 0005](adr/0005-versioning.md).

## The supported API

These modules and items are the embedding API. Everything they make public is
supported:

| Module | What it is for |
|---|---|
| `job` | Requests, `Engine`, `JobHandle`, `JobControl`, `JobResult`, `Outcome`, `job::run` |
| `questions` | Questions, answers, conflict policies, `Options` |
| `capabilities` | What each format can do in this build and on this machine |
| `browse` | `ArchiveIndex`, `EntryInfo` and the other browsing types |
| `worker` | `Worker`, `Limits`, `serve` and the worker protocol types |
| `progress` | `Event`, `Progress`, `Observer`, `channel`, `Meter` |
| `cancel` | `CancelToken`, `scope`, `check`, `Cancelled` |
| `diagnostics` | `Warning` and `scope` |
| `error` | `Error`, `ErrorKind`, `ErrorReport`, `Result` |
| `archive::Format` | Formats, with `from_path`, `detect`, `support` and `check_create` |
| `codec::Filter` | Compression filters, with `detect`, `from_suffix`, `levels`, `reader` and the checks |

The crate root re-exports `Error`, `ErrorKind`, `ErrorReport` and `Result`,
and `check_interrupt`.

## Frontend-only items

The `entry`, `tarball` and `mutation` modules, and the remaining public items
of `archive`, `codec` and the crate root, exist for the `xc` and `xct`
command lines. They are marked `#[doc(hidden)]`, so rustdoc does not show
them and `cargo semver-checks` does not check them. They can change in any
release. Do not use them from an application. If you need something only
they offer, open an issue so it can be added to the supported API.

## Versions

- `xc-core` follows semantic versioning. While it is 0.x, a minor release
  (0.3 → 0.4) may break the supported API and a patch release (0.3.1 →
  0.3.2) may not. From 1.0, only a major release may break it.
- CI runs `cargo semver-checks` against the last `v*` tag. A change it flags
  needs a minor (0.x) or major (1.x) version bump before it is tagged.
- Every release lists its breaking changes in the changelog.
- Enums marked `#[non_exhaustive]` may gain variants in any minor release.
  These include `ErrorKind`, `Event`, `Phase`, `EntryOutcome`, `Warning`,
  `QuestionKind`, `Outcome` and `Availability`. The compiler makes you write a
  wildcard arm for them. Treat a variant you do not know as "unknown": log it
  and fall back to the message.

## Data formats

JSON shapes are a separate promise from the Rust API, because a GUI may
store requests and results and read them back with a later engine.

- Requests, results, events, questions, answers, error reports and
  capabilities serialize with the tags and field names documented in
  [jobs](jobs.md), [events](events.md) and [errors](errors.md). A patch
  release never changes them. A minor release may add fields and variants.
  It removes or renames one only with a changelog entry.
- The engine's readers ignore fields they do not know, but refuse a
  variant they do not know. Write your own readers the same way, and keep a
  fallback for an unknown event or error kind.
- `ErrorKind::code()` strings are stable. A code is never reused for a
  different meaning.
- The worker protocol has a version number ([worker](worker.md)), raised
  whenever a change would make an older client or worker misread a message.
  A client refuses a worker that speaks another version: the job fails with
  `HelperFailed` and says which versions each side speaks. Ship the worker
  binary from the same release as the library you link.

## Rust versions

The minimum supported Rust version is 1.85 (`rust-version` in
`Cargo.toml`). CI builds and tests on 1.85.1. Raising it needs a minor release
while 0.x.

## Features

The default features (`libarchive`, `rar-create`) are supported.
`experimental-bzip3` is not covered by this policy: its format, API and
codec may change in any release. A build without a feature still exposes
the same API. Requests that need the missing feature fail with
`UnsupportedFormat`, and `Format::support()` reports it as unavailable.
