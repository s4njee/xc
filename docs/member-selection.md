# Member selection and source traversal

```sh
xct -cf source.tar --sort=name --exclude-vcs --exclude-caches-all source/
xct -tf source.tar --wildcards --no-wildcards-match-slash 'source/*.rs'
xct -cf local.tar --one-file-system source/
xct -cf selected.tar -T file-list.txt
```

Inclusion operands are literal and anchored at the beginning of the member name
by default. Exclusions are wildcards and can match from any path component.
`--anchored`, `--no-anchored`, `--ignore-case`, `--no-ignore-case`,
`--wildcards`, `--no-wildcards`, and the slash-matching switches are
positional. As in the tested GNU tar 1.35 build, explicit wildcards can match
slashes unless `--no-wildcards-match-slash` was in effect. Recursion allows a
match on an ancestor directory to match descendants. Matching uses native Unix
filename bytes in the tested C locale. [GNU tar's pattern-matching reference](https://www.gnu.org/software/tar/manual/html_node/controlling-pattern_002dmatching.html)

`xct -cf out.tar first --exclude='*.tmp' second` applies the exclusion
to `second` and its contents, not to `first`. Ordinary create takes the
exclusions and recursion setting in effect at each operand, including
settings from `-T`. Incremental create, append, and update gather names
first and use the final exclusions and recursion setting when writing.
Update still uses the matching rules captured at each original operand
when it looks for names in the existing archive.

When update finds an archived directory, it replaces the directory
operand with its current immediate children. Even with
`--no-recursion`, those children can be updated. Child directories
are stored without descending into them. A listed incremental create
with `--no-recursion` remembers child directories in its snapshot
without storing them or their contents.

Create and update report file-selection options left after the last
operand, and finish with status 2. A later `-T` consumes preceding
selection options even when the list is empty. Append does not issue
the unused-option report.

`-X` (`--exclude-from`) accepts newline-delimited patterns from a named file
or from stdin. Non-verbatim `-T` lists can contain filename-selection
directives such as `-C`, `--no-recursion`, `--exclude`, and another `-T`.
Repeated requests for the same list are diagnosed by file identity, even
through an alias. Null-delimited and verbatim file lists treat option-like
names as filenames.

On create, `--exclude-vcs` and `--exclude-backups` omit the reference tool's
built-in names. Directory-local rules can be read with `--exclude-ignore`,
`--exclude-ignore-recursive`, and `--exclude-vcs-ignores`. The latter uses the
GNU tar parsing styles for `.cvsignore`, `.gitignore`, `.bzrignore`, and
`.hgignore`, not the VCS tools themselves. For example, GNU tar's Git-style
ignore-file reader does not treat leading `!` as Git negation. Named ignore
files follow the propagation behavior observed in GNU tar 1.35, including
the special behavior of `.cvsignore`.

`--exclude-tag=FILE` keeps the directory and its tag. `--exclude-tag-under=FILE`
keeps only the directory header, and `--exclude-tag-all=FILE` omits the
directory itself. The corresponding `--exclude-caches` switches use
`CACHEDIR.TAG` and require a valid signature. Tag and ignore filenames are
relative to the directory being scanned. [GNU tar's exclusion reference](https://www.gnu.org/software/tar/manual/tar.html#exclude)

`--sort` chooses native directory order (`none`), bytewise name order, or
inode order. It does not reorder explicitly supplied operands.
`--one-file-system` includes the directory entry for a filesystem boundary
without descending into it. A root named explicitly is still traversed.
`-h` follows symlinks while reading sources, and detects recursive directory
links. `--hard-dereference` writes a separate payload for each regular-file link.
`-l` warns about omitted links without failing an otherwise successful run.

The differential fixtures cover these combinations in the Linux C locale.
GNU's full diagnostic wording in other locales, every option combination,
and all file-list expansion edge cases are still part of the compatibility
audit. Incremental scan diagnostics for excluded directories and some
failure paths through chained directory changes are not yet a full match.
