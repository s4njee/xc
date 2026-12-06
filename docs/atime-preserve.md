# Preserving source access times

`xct --atime-preserve` and `xct --atime-preserve=replace` save the access time before reading a source file and restore it on the same open file descriptor. Restoring atime can change the inode's status-change time (ctime). The modification time (mtime) is left alone. The writer and deferred source removal accept the ctime changes caused by their own restoration without accepting unrelated source replacements.

```sh
xct --atime-preserve -cf backup.tar tree/
xct --atime-preserve=system -df backup.tar
```

`--atime-preserve=system` asks Linux not to advance access times while reading regular files and directories. It also applies to the cache tag check. It works on files the caller owns, or when the caller has the necessary privilege. If Linux rejects a no-atime open during archive creation, xct does not retry an ordinary open. It reports the omission and continues with later inputs. [Source read failures](source-read-failures.md)

Replace mode restores directory access times after ordinary traversal, but not during incremental directory scans. System mode also avoids updating directory access times during those scans, making it the better choice for listed incremental backups. Neither method controls how the filesystem updates timestamps outside these reads.

Verified against GNU tar 1.35 on Linux for create, append, sparse input, compare, verify, repeated hardlinks, listed incremental creation, and deferred source removal. This option does not change file timestamps restored from an extracted archive or the archive file's own access time.

[GNU tar manual on file attributes](https://www.gnu.org/software/tar/manual/html_node/Attributes.html)
