# 0006 — Workspace layout

Accepted 2026-12-06. Backlog: FND-3.

## Context

Until FND-3 a single crate held the engine, the `xc` command line, the whole
`xct` GNU tar frontend, terminal rendering and the C shims that only `xct`
needs. An embedding app would have pulled in `clap`, `indicatif` and `console`
and an engine that prints to the terminal and installs signal handlers.

## Decision

The repository is a Cargo workspace with three packages:

| Package | Kind | Holds |
|---|---|---|
| `crates/xc-core` | library | Formats, codecs, the entry model, walking, extraction, progress and diagnostic hooks. No CLI or terminal crate. |
| `crates/xct` | library | The GNU tar frontend: option parsing, tape and RMT code, and the C shims. Depends on `xc-core`. |
| `crates/xc-cli` | binaries | The `xc` and `xct` programs, the terminal progress renderer and the integration tests. Depends on `xc-core` and `xct`. |

Both programs are built from `xc-cli` so that its integration tests can run
`xc` and `xct` side by side, which Cargo allows only for binaries of the
test's own package. The `xct` binary is a thin wrapper around `xct::main`.

`xc-core` reports to its caller instead of the terminal:

- Progress goes to a caller-supplied `progress::Observer`.
- Warnings go to a handler installed with `diagnostics::set_handler`, as typed
  `diagnostics::Warning` values that the frontend formats.
- Each job is cancelled through its own `cancel::CancelToken` (API-3);
  mapping a signal to a cancellation is the frontend's job.
- Archive output to a stream is a caller-supplied writer, never the process's
  standard output.

A test in `xc-core` fails the build if its source mentions `println!`,
`eprintln!`, `io::stdout()`, `io::stderr()`, `process::exit` or `sigaction`.

## Consequences

- The warning handler is still process-wide. API-4 replaces it with
  per-job events. (The process-wide interrupt flag became per-job tokens
  in API-3.)
- Engine items that `xct` uses are public. ADR 0005 keeps them unstable until
  API-10 says otherwise.

## Alternatives considered

- **An `xct` package with its own binary.** Cargo would then not give the
  shared integration tests a path to both programs, and a test-only copy of
  either binary would collide with the real one in `target/`.
- **Keep one crate with Cargo features to drop the CLI.** Leaves the engine
  and frontends in one namespace, so nothing stops the engine from calling
  into a frontend again.
