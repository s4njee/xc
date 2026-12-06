# 0005 — Versioning of xc-core

Accepted 2026-12-06. Backlog: FND-2, API-10.

## Context

The GUI will depend on `xc-core` as a library. The crate's public surface
today was shaped by its two command-line frontends, not by an embedding app,
and it will change heavily through E1.

## Decision

`xc-core` follows semantic versioning from 0.x. While it is 0.x, a minor
version bump may break the API and a patch release may not. API-10 adds a
written stability policy that says which modules are the supported embedding
API and which exist only for the `xc` and `xct` frontends. The command-line
programs keep their own compatibility promises, independent of the crate
version.

## Consequences

- Until API-10, every public item of `xc-core` is unstable, including the
  modules that were made public only so `xct` could move into its own crate.
- The GUI pins an exact `xc-core` version or a git revision until 1.0.
- Breaking changes are listed in a changelog from the first tagged release.

## Alternatives considered

- **Start at 1.0.** Promises stability the API does not yet have.
- **No versioning, git revisions only.** Works for one consumer, but gives
  no signal about what changed.

## Follow-up (API-10)

The stability policy is [`docs/api-stability.md`](../api-stability.md). The
supported modules are `job`, `questions`, `capabilities`, `worker`,
`progress`, `cancel`, `diagnostics`, `error`, `archive::Format` and
`codec::Filter`. The rest is `#[doc(hidden)]` and exists for the
frontends only. `cargo semver-checks` runs in CI against the last `v*` tag.
