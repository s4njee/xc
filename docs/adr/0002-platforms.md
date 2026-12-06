# 0002 — Platforms

Accepted 2026-12-06. Backlog: FND-2, PLT-1, PLT-2, PLT-4.

## Context

`xc` is packaged and tested only on x86-64 GNU/Linux. The GUI is meant to sit
beside the xsync two-pane app, which targets macOS and Linux.

## Decision

v1 of the engine supports Linux and macOS, each on x86-64 and arm64. CI builds
and tests all four. Windows is a P2 follow-on (PLT-4) and is not a v1
constraint.

## Consequences

- Linux-only code (tape devices, SELinux, some xattr and ACL handling) sits
  behind `cfg(target_os = "linux")` or a Cargo feature, and the engine reports
  it through capability queries (API-8) rather than failing at run time.
- The engine must not depend on a system libarchive or an installed UTF-8
  locale (PLT-2), because neither can be assumed on a desktop.
- POSIX APIs are acceptable in the engine for v1. Abstractions for Windows are
  not built ahead of PLT-4.

## Alternatives considered

- **Linux only for v1.** Smaller, but would not serve the xsync GUI.
- **All three desktop platforms for v1.** Windows path, permission and
  metadata semantics differ enough to delay the GUI gate by months.
