# 0001 — Integration model

Accepted 2026-12-06. Backlog: FND-2, API-9.

## Context

The GUI is a Rust desktop app. It can use the archive engine either by
linking it as a library or by talking to a separate process. Linking is
fastest and simplest: no serialization, no process management, shared types.
But some of the engine is C (libarchive reads ZIP, 7z and RAR), and every
archive the GUI opens is untrusted input. A memory-safety bug in a reader would
then run inside the GUI process.

## Decision

The GUI links `xc-core` in process and calls it directly. Any job can instead
run in an out-of-process worker (API-9) that speaks the same request, event and
result types over a pipe. The GUI chooses per job; the default for archives
from untrusted sources, and for anything handled by C code, is the worker once
API-9 lands.

## Consequences

- Job requests, progress events, questions and results (API-1, API-4, API-5,
  API-6) must be plain data that can be serialized, not closures or
  references into engine state.
- The worker is the same engine in a second process, not a second
  implementation. Tests run every job type both ways.
- Until API-9 exists, the GUI runs everything in process and relies on
  fuzzing (SEC-1) and resource limits (EXT-4).

## Alternatives considered

- **Worker only.** Safer by default, but adds latency to every listing and
  preview and makes the simplest integration depend on process management.
- **In process only.** Simplest, but puts libarchive's attack surface inside
  the GUI with no way out.
