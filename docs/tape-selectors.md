# Legacy tape selectors and the default archive

Use `-f PATH` for an explicit archive file or device. Without `-f` or a
drive selector, `xct` uses `TAPE` if set, then its build-time default.
The stock build defaults to standard input or output and rejects
`-[0-7][lmh]` with GNU tar 1.35's usage diagnostic. Setting `TAPE` does
not enable the selectors.

To build with drive selection, give `XC_DEFAULT_ARCHIVE` a path ending
in a unit digit from 0 to 7, optionally followed by a density letter.

```sh
XC_DEFAULT_ARCHIVE=/dev/rmt0 cargo build --release --locked --bin xct
# With the resulting binary, -2m selects /dev/rmt10.
```

Without a letter suffix, `l`, `m`, and `h` add 0, 8, and 16 to
the unit. With a suffix, the selector replaces both the unit and the
letter. For example, a default of `/dev/rmt0l` makes `-2m` select
`/dev/rmt2m`. The selected name works like another `-f` and respects
the ordinary local or remote archive rules. Use
`xct --show-defaults` to inspect the compiled default.

The normal-build diagnostics are checked against GNU tar 1.35. The
configured spelling follows GNU's documented mapping. An upstream
1.35 build configured with a tape path can crash when it encounters the
selector, so the mapping tests check the resulting names and archive
behavior rather than reproducing that crash. The hidden `-8` and
`-9` spellings are recognized and rejected as GNU tar does.

Selecting a device name is separate from physical tape support. The
drive mapping is tested with regular-file stand-ins. Remote read and
write switching have simulated RMT fixtures. For named local drives,
see [Linux tape support](linux-tape.md) and
[multi-volume support](multi-volume.md).

[GNU tar's media chapter](https://www.gnu.org/software/tar/manual/html_chapter/Media.html)
