# Errors

Every public engine function returns `xc_core::Result`, whose error is an
`xc_core::Error`. A frontend picks its dialog from the error's kind and shows
the English message, or translates the kind's code. This page is the contract
for consumers.

## What an error carries

| Accessor | What it gives |
|---|---|
| `kind()` | An `ErrorKind`: what went wrong, in terms a caller can act on. |
| `code()` | The kind's stable identifier, such as `"corrupt"`, for translation and logs. |
| `suggestion()` | What the user can do about it, in English, when there is something. |
| `archive()`, `member()` | The archive and member the error concerns, when known. |
| `Display`, `message()` | `{error}` is the outermost message. `{error:#}` and `message()` are the whole chain, joined by `": "`, as the `xc` CLI prints it. |
| `is::<E>()`, `downcast_ref::<E>()`, `causes()` | Causes in the chain, including the payload of an `io::Error` and a frontend's own errors that came back through the engine. |

The message is the engine's English text. Adding kinds did not change it: the
CLI prints the same words as before.

## Kinds

| Kind | Code | Means | A GUI might |
|---|---|---|---|
| `NotAnArchive` | `not_an_archive` | The input is not an archive or compressed stream xc recognizes, such as an empty or plain text file. | Say the file is not an archive. |
| `UnsupportedFormat` | `unsupported_format` | The format is recognized, but this build or operation cannot handle it: a compiled-out codec, a name tar cannot store, a socket as input. | Name what is missing. |
| `UnsupportedMethod { method }` | `unsupported_method` | A member uses a method xc does not support, such as encryption. | Name the method. |
| `PasswordRequired` | `password_required` | Reserved for encrypted archives (API-6). | Ask for the password. |
| `WrongPassword` | `wrong_password` | Reserved for encrypted archives (API-6). | Ask again. |
| `Corrupt { entry, offset }` | `corrupt` | The archive's structure or data is damaged: a bad checksum, an undecodable stream, an inconsistent header. | Offer to extract what can be read. |
| `Truncated` | `truncated` | The archive or stream ends early. | As for `Corrupt`. |
| `LimitExceeded { limit }` | `limit_exceeded` | A safety limit was reached; `limit` names it. | Name the limit. |
| `UnsafePath { entry }` | `unsafe_path` | A member's path or link would leave the destination. | Warn about the archive. |
| `Conflict` | `conflict` | The destination already exists and the request does not replace it, or it changed underneath the job. | Offer to replace or rename. |
| `SourceChanged` | `source_changed` | An input changed while it was being read. | Offer to retry. |
| `InvalidRequest` | `invalid_request` | The request's options are invalid or contradict each other. | Fix the form; this is the frontend's bug or the user's input. |
| `Io { path, op, os_error }` | `io` | Reading or writing a file failed for another reason. | Show the message. |
| `NoSpace` | `no_space` | The destination is full. | Say so. |
| `PermissionDenied` | `permission_denied` | The operating system refused access. | Say so. |
| `HelperMissing { helper }` | `helper_missing` | An external program or component the operation needs, such as RARLAB `rar` or a UTF-8 locale, is missing. | Explain how to install it. |
| `HelperFailed { helper }` | `helper_failed` | An external program ran and failed. | Show the message. |
| `WorkerCrashed { exit_code, signal }` | `worker_crashed` | The [worker process](worker.md) stopped without a result: a crash, a kill, or a resource limit. | Say the archive may be damaged or hostile; the app itself is unaffected. |
| `TimedOut` | `timed_out` | The worker sent nothing for longer than the caller allowed, and was stopped. | Offer to try again. |
| `Cancelled` | `cancelled` | The job was cancelled. Not a failure. | Show nothing. |
| `Other` | `other` | Not classified yet. Seeing it is a bug: please report it. | Show the message. |

`ErrorKind` is `#[non_exhaustive]`: match it with a fallback arm.

## How the kind is chosen

The engine builds errors with context as it unwinds, and the most specific
cause decides the kind:

1. A cancellation anywhere in the chain makes the error `Cancelled`.
2. Otherwise the outermost kind the engine assigned explicitly wins. For
   example, a damaged tar header is `Corrupt`, and stays so after
   "archive member a/b" is added above it.
3. Otherwise the first operating-system error below decides: a full disk is
   `NoSpace`, refused access is `PermissionDenied`, an existing file is
   `Conflict`, an early end is `Truncated`, bad data is `Corrupt`, and any
   other is `Io`.

Decoders separate their errors from the input's. An error reading the
compressed bytes comes back unchanged, so a disk error under a `.tar.gz` is
still `Io`. An error the gzip, bzip2, xz or Zstandard decoder raises about
the data is `Corrupt`, or `Truncated` when the stream ends early. For ZIP,
7z and RAR, libarchive's failed reads of the file are I/O errors and its
other errors are about the archive's contents.

Input that does not start like a tar archive and carries no `ustar` magic is
`NotAnArchive`. In a recognized compressed stream the same failure is
`Corrupt`, since damage is the likelier cause.

## Pinned by tests

- `crates/xc-cli/src/main.rs` (`error_kinds`) runs each failure the `xc`
  commands can report and checks its kind and message.
- `crates/xc-core/tests/malformed_input.rs` truncates and corrupts tar, gzip,
  bzip2, xz, Zstandard, ZIP and 7z archives at several points, and raw
  streams of each codec. Every case is `Corrupt` or `Truncated`, or reads
  successfully where the damage hit unchecked payload bytes; never `Io`,
  `Other` or a panic. Empty, text and random input are `NotAnArchive`.

## Reports

An `ErrorReport` is an error as plain data, for a job's result or a message
from another process: `kind`, `message` (the whole chain), `suggestion`,
`archive` and `member`. `ErrorReport::from(&error)` makes one and
`to_error()` turns it back into an `Error` with the same kind, message and
paths; the underlying error values (`is`, `downcast_ref`) are not kept.

In JSON the kind is tagged by its code, with its parameters beside it:

```json
{"kind": {"code": "corrupt", "entry": "a.txt", "offset": null},
 "message": "header checksum mismatch", "suggestion": "The archive is damaged. …",
 "archive": "a.tar", "member": "a.txt"}
```

## For frontends that use `anyhow`

`xc_core::Error` implements `std::error::Error`, so `?` turns it into an
`anyhow::Error`. To downcast a frontend's own error type after it passed
through the engine, use `xc_core::error::causes`, or `Error::into_anyhow`
and `xc_core::error::unwrapped`, which return the original `anyhow` chain.
`xc_core::error::Context` adds context to an engine result without losing its
kind.
