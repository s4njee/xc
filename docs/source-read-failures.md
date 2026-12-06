# Source read failures in xct

When creating, appending to, or updating a tar archive, `xct` continues after an unreadable source. It omits a file that cannot be opened and an unreadable directory does not prevent processing readable siblings. An input error before the member header does not leave a long-name or PAX record attached to the next member.

If a source shrinks after its header has been written, `xct` preserves the bytes already read and pads the rest of the declared payload with zeros. It can then finish subsequent members and write the archive's end markers. A source that changes without shrinking is still reported as changed. Neither case authorizes removal of the affected source under `--remove-files`.

By default, an unreadable input returns status 2 and a source that shrinks or changes returns status 1. With `--ignore-failed-read`, those source problems alone do not cause a nonzero exit. `--warning=no-failed-read` suppresses the warnings for downgraded I/O errors. Use `--warning=no-file-shrank` or `--warning=no-file-changed` to suppress the separate warnings about a changing file. Warning controls do not change the status.

Output failures are still fatal. This GNU-style recovery belongs to `xct`. `xc` rejects a failed archive creation without publishing a partial named output or replacing an existing destination.

During ordinary noninteractive writes, `xct` scans the input tree before encoding. A diagnostic from that scan can therefore appear earlier than it does in GNU tar. Fixtures cover GNU and PAX archives, both ordinary and sparse inputs, and the distinction between source and output failures.

[GNU tar manual on failed reads](https://www.gnu.org/software/tar/manual/html_node/Ignore-Failed-Read.html)
