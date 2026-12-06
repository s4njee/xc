# Interactive member selection

```sh
xct -cvwf archive.tar project
xct -cwM -L 65536 -f part.01 -f part.02 project
xct --confirmation -xf archive.tar
cat archive.tar | xct -xOw -f -
```

`-w`, `--interactive`, and `--confirmation` enable per-entry prompts.
Reply with a line beginning with `y` or `Y` to approve. Any other reply,
including end of input, declines. Answers are interpreted as in the
C locale. Prompts are flushed before waiting for a reply.

On an ordinary create, declining a directory also skips its traversal.
Incremental creation plans its member list first and prompts for each
planned entry independently, including children of a declined directory.
It sorts explicit file operands by name, as GNU tar does.
Append and update prompt for an input operand and again at the point
where it is added. Concatenate prompts once per input archive. An
unchanged update operand does not prompt. During extraction, declining a
directory record does not decline the archived entries below it.

Prompts use the same output as member listings, including
[`--index-file`](index-file.md). Prompts normally read replies from
stdin. If stdin is already the input archive or used for a file list,
`xct` reads replies from the controlling terminal at `/dev/tty` instead.
If there is no controlling terminal, the first attempted prompt fails.

While creating a [multi-volume archive](multi-volume.md), member
confirmations and the volume menu take turns reading stdin. The volume
menu writes to stderr. If `-T -` consumes stdin, use `-F` or supply all
volume paths up front so the volume menu does not need to read it.
Interactive multi-volume append and update likewise alternate member
confirmations with volume changes as needed. They scan the existing
volumes first. If you decline every addition, the existing archive is
left unchanged.

GNU tar 1.35 accepts `-w` on `--delete` but does **not** prompt before
deleting archive members. `xct` matches that behavior. List, compare,
and label checks also do not prompt.
[GNU tar confirmation reference](https://www.gnu.org/software/tar/manual/tar.html).
