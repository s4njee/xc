# SELinux file contexts

`xct --selinux` stores Linux file contexts for regular files, directories,
and symbolic links in the GNU tar PAX field `RHT.security.selinux`.
The switch selects POSIX/PAX when creating an archive. A later incompatible
`--format` is rejected on write. `--no-selinux` turns off context handling
without changing the selected archive format. Context handling is off by default.

```sh
xct --selinux -cf backup.tar tree
xct --selinux -tvvvf backup.tar
xct --selinux -xf backup.tar -C restored
```

Verbose listing uses a dot after permissions for labeled members, unless
an enabled ACL takes precedence. An extra `-v` shows the context in an
`s:` line. Listing does not require a running SELinux policy.

Context collection and restoration use the kernel's raw
`security.selinux` attribute, independent of generic `--xattrs` filters.
`xct` does not translate labels through a userspace context daemon. The
destination must support the stored context and authorize relabeling. If
a relabel is rejected, the member remains extracted and `xct` reports a
warning. `--warning=no-xattr-write` hides that diagnostic. Restoring a
symlink's context uses procfs to anchor the operation at its open parent
directory and does not follow the link.

The CLI tests check PAX listing and option order, nonfatal relabel failures,
and archive exchange in both directions with GNU tar on a labeled
filesystem. The live round-trip test skips when the temporary filesystem
lacks SELinux labels or the test process cannot set an alternate context.
