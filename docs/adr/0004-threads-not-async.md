# 0004 — Synchronous engine, thread-based jobs

Accepted 2026-12-06. Backlog: FND-2, API-1, API-3, API-4, API-6.

## Context

The GUI must never block its UI thread on archive work. It might use any UI
toolkit, and any async runtime or none. Most of the engine's work is blocking
file I/O and CPU-bound compression, and libarchive is a blocking C library.

## Decision

The engine's functions are synchronous. A job runs on a thread the engine owns
and reports to the caller through channels: progress events and questions
flow out, answers and cancellation flow in. The engine does not depend on an
async runtime. A caller that uses one bridges the channels itself.

## Consequences

- Job handles, events and results are `Send` (API-2). Process-wide state, such
  as today's SIGINT flag, becomes per-job state (API-3).
- Cancellation is cooperative: workers check a per-job token between bounded
  units of work, often enough to stop within 250 ms.
- A question from the engine (API-6) blocks only the job's thread until the
  caller answers.
- The CLI uses the same job API and renders its events to the terminal.

## Alternatives considered

- **An async engine (for example on tokio).** Forces a runtime on every
  caller, and most of the work would still run in `spawn_blocking`.
- **Callbacks on the job thread.** Simpler for the engine, but easy for a
  caller to block a job or touch UI state from the wrong thread.
