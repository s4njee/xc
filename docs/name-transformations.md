# Name transformations in xct

Preview the effective names before extracting:

```sh
xct -tf backup.tar --transform='s,^old/,restored/,S' --show-transformed-names
xct -xf backup.tar --transform='s,^old/,restored/,S' -C destination
xct -cvf backup.tar --transform='s,^project,release,' --show-stored-names project
```

Expressions use a sed-style substitute command with an arbitrary delimiter.
Basic regular expressions are the default. The `x` flag enables extended
expressions and `i` ignores case. Use `g` for all matches, a number for a
particular match, or the two together to replace matches starting at that
position. Replacements support `&`, numbered captures, and the GNU case controls (`\L`, `\U`, `\l`, `\u`, `\E`). Rules run in command-line order,
including when supplied in one expression separated by semicolons.

By default a rule applies to member names and both kinds of link targets.
Use `R`, `S`, and `H` to disable those scopes for a rule, or use
`flags=` with the scopes you want for following rules. For example,
`flags=rh` keeps member and hardlink rewriting but leaves symbolic link
targets alone. Use `--xform` as an alias for `--transform`.

List and extraction operands and exclusions refer to stored names.
On reads, substitution happens before `--strip-components`, which does not
strip symbolic link targets. The verbose output normally shows original
member names and effective link targets. The `--show-transformed-names`
and `--show-stored-names` aliases show effective member names as well.

`xct -xf archive.tar --strip-components=2 a/b/file` selects the
stored name `a/b/file` and restores it as `file`. A selected member
with too few path components is skipped during extraction. A hardlink
target is stripped too. If its name disappears, the link fails and
extraction continues with later members. See also [stdout extraction](stdout-extraction.md).

Extraction still checks resolved member and link paths against the
destination. Leading slash and parent prefixes introduced by a rule in
member names or hardlink targets are removed. A transformed symbolic link
target that would leave the selected destination is rejected.
Repeated separators can leave a leading slash after stripping. Ordinary
disk extraction refuses to write an absolute suffix outside the selected
directory. With `--one-top-level`, the suffix stays inside that root.

Linux fixtures compare C-locale filename bytes, matching and selection,
archive writes and reads, link targets and inode identity, and diagnostics
for malformed expressions against GNU tar 1.35. Combining a transform
with incremental dump directories is not implemented. Other locales,
ownership and unusual combinations of restore options, and exact
verification diagnostics are not covered by these fixtures. Use the
[GNU tar name transformation reference](https://www.gnu.org/software/tar/manual/tar.pdf#page=127)
for the expression language.
