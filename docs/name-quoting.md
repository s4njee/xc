# Filename quoting in xct

`--quoting-style` changes how member names are printed. It does not change which members match, how they are stored, or where files are extracted.

```sh
xct -tvf backup.tar --quoting-style=shell-escape
xct -tf backup.tar --quoting-style=escape --quote-chars=' :'
xct -tf backup.tar --no-quote-chars=':'
```

The available styles are `literal`, `shell`, `shell-always`, `shell-escape`, `shell-escape-always`, `c`, `c-maybe`, `escape` (the default), `locale`, and `clocale`. The two extra-character options can be repeated. A removal only affects the extra characters and cannot disable escapes required by the style. Command-line options can undo additions from `TAR_OPTIONS`.

GNU tar 1.35 differential fixtures check listings, link targets, missing-member diagnostics, comparison reports, and verbose tar creation on stdout. They compare both C and C.UTF-8, including control characters, printable multibyte characters, and invalid UTF-8 filename bytes. `locale` and `clocale` use the character locale's punctuation fallback. `xct` does not ship GNU tar's message translations.

Archive and extracted payload streams are not quoted. The raw dumpdir records shown under verbose incremental listing also stay unquoted, like GNU tar.

[GNU tar manual on quoting member names](https://www.gnu.org/software/tar/manual/html_node/quoting-styles.html)
