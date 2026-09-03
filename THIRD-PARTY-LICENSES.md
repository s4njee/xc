# Third-party licences

## unrar (RARLAB) — bundled only when the `rar` feature is enabled

`xc` reads RAR archives using RARLAB's UnRAR, vendored through the `unrar-ng`
crate. The Rust bindings are MIT OR Apache-2.0; the C sources they compile are
**not** open source and carry the UnRAR licence, reproduced in full below as
that licence requires.

This is why `xc` can read RAR but can never write it, and why the `rar` feature
exists: build with `--no-default-features` to produce an `xc` containing none
of this code. Such a build still recognizes a RAR archive and says it cannot
read it, rather than calling the format unrecognized.

The following paragraph is reproduced verbatim, as clause 2 of the UnRAR
licence requires of anyone distributing it as part of other software:

> UnRAR source code may be used in any software to handle
> RAR archives without limitations free of charge, but cannot be
> used to develop RAR (WinRAR) compatible archiver and to
> re-create RAR compression algorithm, which is proprietary.
> Distribution of modified UnRAR source code in separate form
> or as a part of other software is permitted, provided that
> full text of this paragraph, starting from "UnRAR source code"
> words, is included in license, or in documentation if license
> is not available, and in source code comments of resulting package.

The full UnRAR licence ships inside the `unrar-ng-sys` crate at
`vendor/unrar/license.txt`.

## Everything else

All other dependencies are used under their own permissive licences (MIT,
Apache-2.0, BSD, zlib or similar). `cargo tree` lists them; `cargo license` or
`cargo about` will render the set for a distribution.
