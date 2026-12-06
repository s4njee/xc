# PAX header options in xct

Use `--pax-option` to control extended metadata in POSIX/PAX archives.
The option defaults the writer to POSIX/PAX unless you specify a format.
You can also apply it when listing, extracting, or comparing an existing
archive, including GNU and ustar archives.

```sh
xct -cf release.tar --mtime=@0 --numeric-owner \
    --pax-option='delete=atime,delete=ctime,exthdr.name=%d/PaxHeaders/%f' project
xct -tvf release.tar --numeric-owner --pax-option='uid:=1000,gid:=1000'
```

- `delete=PATTERN` drops matching generated fields on write and ignores
  matching stored per-member fields on read. It does not erase defaults from
  an archive's global header. GNU protects structural keys such as
  `GNU.sparse.realsize`, `GNU.dumpdir` and `GNU.volume.offset` against
  overriding and deletion.
- `KEY=VALUE` sets a global default. An archive's global header can
  supersede it on read, and a stored per-member keyword takes precedence.
- `KEY:=VALUE` replaces a generated field on write or overrides archive
  values on read. On write, GNU tar only creates a per-file header when that
  member was already going to generate extended metadata. When a global
  header is emitted, it also carries the per-file override list.
- `exthdr.name` and `globexthdr.name` control the names of the header
  records themselves, not the names extracted to disk. Templates understand
  `%d`, `%f`, `%p`, `%n`, and `%%`. The first two expand to the source
  directory and basename. The next two expand to the process ID and the
  global header sequence number. `exthdr.mtime` and `globexthdr.mtime`
  set the header timestamps in whole seconds. Brace expansion supports
  textual dates, `{@SECONDS}`, and `{./path/to/file}` for a reference file's
  mtime. See [date options](date-options.md).

```sh
xct -cf volunteer.tar \
    --pax-option='globexthdr.name=headers/global.%n,globexthdr.mtime=0,comment=release' project
```

Named uncompressed archives can contain global PAX records when appending,
updating, concatenating, and deleting. Append and update preserve the
existing records and use the last member's format for new headers. GNU tar
does not let you add new global overrides with an archive mutation command.
Its delete operation drops global headers unless a successful `-V` guard
already consumed the initial labelled header. `xct` follows these rules.

The Linux fixtures compare extended header names, timestamps, keywords,
ownership, extracted bytes, and continued volume headers against GNU tar
1.35. GNU's full date grammar, unusual locale conversions, and recovery
diagnostics for malformed field values are still open.
[GNU tar's PAX keyword reference](https://www.gnu.org/software/tar/manual/html_chapter/Formats.html)
