# Removing sources after archiving

```sh
xct -czf backup.tar.gz --remove-files project
xct -rf backup.tar --remove-files completed-report
xct -uf backup.tar --remove-files changed-report
```

`--remove-files` removes source entries that create, append, or update
actually put in the archive. It does not remove unchanged update inputs
or entries skipped because of an exclusion or date cutoff. It has no
removal effect on list, extract, compare, delete, or concatenate.

Directories are removed only if they are empty after their archived
children have been removed. A nonempty directory is reported as an
error, and its remaining contents stay on disk. A symlink archived as a
link is itself unlinked, and not its target. With `--dereference`, a
symlink to a file still only unlinks the original name. Traversing a
symlink to a directory can archive and remove entries in that target
directory, but the directory symlink is not removed as a directory.

`xct` waits for the writer or compressor to finish successfully and for
optional verification to pass before it starts removing sources. A
failed archive write therefore leaves the sources in place. If one input
could not be scanned but the other inputs were successfully archived,
the archived inputs can still be removed despite the nonzero exit.
`xct` checks the original parent and entry identities before removal
and reports detected replacements as errors. This is not an atomic
snapshot, so avoid concurrent changes to input trees. GNU tar can start
removing earlier entries while output is still in progress.
[GNU tar manual](https://www.gnu.org/software/tar/manual/html_node/remove-files.html).
