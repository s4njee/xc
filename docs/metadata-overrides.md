# Ownership and permissions in xct

These options change the metadata written for each new archive member.
They do not change the source files.

```sh
xct -cf release.tar --owner-map=users.map --group-map=groups.map \
    --owner='release:1000' --group='release:1000' \
    --mode='u=rwX,go=rX' project
xct --numeric-owner -tvf release.tar
```

Each map line contains a source account and its replacement. Account names
are resolved on the machine creating the archive. Use `+ID` for a numeric
ID or `name:ID` to set both parts of a replacement without a local
account lookup. Blank lines and comments starting with `#` are ignored.
Quote names containing spaces. For example:

```text
# users.map
+1001 "Build Service:3000"
root +1000
```

The first entry for a source ID wins, including across repeated map
options. The corresponding `--owner` or `--group` applies only when the
map does not match. `--numeric-owner` still applies the maps, but leaves
names out of the archive. On extraction the maps themselves have no
effect. Use `--numeric-owner` when restoring or comparing to use the
stored IDs instead of resolving archived names.

`--mode` accepts octal values or symbolic changes applied from left to right.
For example, `g=u,o-rwx` copies the current user permission bits to the
group and clears the permissions for others. `X` affects directories and
entries with an execute bit already set. Omitting the user classes uses
the process umask, while an explicit `a` applies to all classes. A bare
octal mode such as `0755` preserves directory set-ID bits it does not
mention. `00755` or `=755` explicitly clears them.

GNU and POSIX/PAX archives can represent IDs too large for the legacy
octal header fields. For v7 and ustar, `xct` reports out-of-range IDs
and omits those members, leaving an archive of the members it could write.
GNU-format name fields have a fixed width. Use POSIX/PAX when full long
account names must survive a round trip.

The comparison fixtures use GNU tar 1.35 on Linux. Privileged restore
of arbitrary mapped IDs and all locale and extended ACL interactions
are not covered by these fixtures.
[GNU tar metadata overrides](https://www.gnu.org/software/tar/manual/html_section/create-options.html)
