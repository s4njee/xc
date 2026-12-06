# GNU-style restore policies

```sh
xct -xf backup.tar --skip-old-files
xct -xf backup.tar --keep-newer-files -C project
xct -xf backup.tar --one-top-level=restored --backup=numbered
```

`--keep-old-files` (`-k`) leaves existing files alone, reports conflicts, and
continues extracting subsequent members before returning a failure status.
`--skip-old-files` does the same without treating existing files as errors.
`--keep-newer-files` keeps non-directory files that are newer than or the
same age as their archived copies. These choices concern the destination,
not member selection.

`--overwrite` updates an ordinary existing file in place, so another
hardlink to it can see the new contents. Default file replacement unlinks
the existing name and creates a new file. `--unlink-first` checks removal
before extraction, and `--recursive-unlink` can replace a nonempty directory,
including one whose old contents are not in the archive. Recursive removal
stays inside the extraction root. GNU tar rejects conflicting old-file
policies from the same option source.

`--no-overwrite-dir` does not apply archived metadata or temporarily widen
the permissions of existing directories. Adding children can still change
a directory's mtime through normal filesystem behavior. Directories created
by extraction still get their archived metadata. This follows patched GNU
tar, including Ubuntu 24.04, rather than the original GNU tar 1.35 behavior
that could restore an archived mtime. `--overwrite-dir` re-enables ordinary
directory restoration. [Ubuntu's GNU tar update](https://ubuntu.com/security/CVE-2026-5704)
`--delay-directory-restore` postpones directory attributes until extraction
is finished. `--no-delay-directory-restore` restores them as extraction leaves
the directory, except where delayed links or incremental restore require
waiting. `--keep-directory-symlink` follows an existing directory symlink
only if it resolves inside the extraction root.

`--one-top-level` derives a directory from a recognized archive suffix.
Use `--one-top-level=DIR` for a stream or an archive without a recognized
suffix. The explicitly chosen directory is a destination, like `-C`. Archive
member paths remain confined to it. Members already prefixed with the chosen
directory are not nested a second time. Combining one-top-level extraction
with incremental restore is not implemented.

`--backup` can make simple backups (`file~`), numbered backups (`file.~1~`),
or use numbered backups only where numbered versions already exist. Choose
`simple`, `numbered`, `existing`, or `none` with `--backup=CONTROL`, or supply
a default with `VERSION_CONTROL`. `--suffix=SUFFIX` enables backups and changes
the suffix for simple backups. `SIMPLE_BACKUP_SUFFIX` sets the default suffix.
A failed regular-file extraction attempts to restore the backup rather
than leaving a partial replacement. When creating a named archive with
backups enabled, `xct` finalizes a temporary archive before moving the
existing destination aside. For [multi-volume archives](multi-volume.md),
each existing local volume is backed up just before its replacement opens.

The Linux fixtures compare file contents, directory metadata, inode reuse,
and conflict status with GNU tar 1.35. Not every interaction with extended
metadata, extraction filters, or platform permissions is covered. See
[GNU tar's extraction options](https://www.gnu.org/software/tar/manual/tar.html#extract-options).
