# Architecture decision records

These records hold the decisions that the GUI work in the
[backlog](../../backlog.md) depends on. Each one is made once, here, and is not
reopened story by story. To change a decision, add a record that supersedes it
and mark the old one as superseded.

| Record | Decision | Status |
|---|---|---|
| [0001](0001-integration-model.md) | The GUI links `xc-core` in process; an out-of-process worker is available for untrusted input | Accepted |
| [0002](0002-platforms.md) | v1 targets Linux and macOS on x86-64 and arm64; Windows follows | Accepted |
| [0003](0003-backends.md) | libarchive stays the reader for ZIP, 7z and RAR, vendored statically; writers are chosen per feature | Accepted |
| [0004](0004-threads-not-async.md) | The engine is synchronous and thread-based, and reports through channels | Accepted |
| [0005](0005-versioning.md) | `xc-core` follows semver from 0.x with a written stability policy | Accepted |
| [0006](0006-workspace-layout.md) | The repository is a workspace of `xc-core`, `xct` and `xc-cli` | Accepted |

Format: context, decision, consequences, and the alternatives that were
considered. Dates are when the record was accepted.
