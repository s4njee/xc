# E0 usability study protocol

This is the repeatable release-gate protocol for E0. xc collects no usage
telemetry. Run this study only with informed participants and retain aggregate
results, not command histories or source paths.

## Participants and success rule

Recruit at least ten people who have used command-line tools but do not
contribute to xc. Give each participant the same clean fixture directory and no
codec reference material. A first attempt is successful only when it completes
the requested task without destructive output, codec flags, or facilitator
intervention. The E0 gate is at least 80% first-attempt success for every core
job. Any destructive misunderstanding blocks release until it produces a CLI,
help, or regression-test change.

## Tasks

1. Pack `photos/` without choosing an archive name.
2. See the members of the generated archive.
3. Check the archive without writing files.
4. Move `photos/` aside, then restore the archive; the result must be
   `photos/` again, not `photos/photos/`.
5. Restore only `photos/config.yml` to a stated directory.

The intended commands are `xc pack photos/`, `xc list photos.tar.zst`,
`xc check photos.tar.zst`, `xc unpack photos.tar.zst`, and
`xc -x --member photos/config.yml photos.tar.zst restore`. The selective
restore remains an expert-but-copyable form because it exposes the member path
and destination deliberately.

## Aggregate record

For each task, record only participant count, first-attempt successes, attempts
after reading `xc help examples`, and a short normalized misunderstanding label.
Do not record archive names, filesystem paths, shell history, or environment
values. Store the dated aggregate next to the release evidence and include the
xc version, OS family, task fixture revision, and whether a TTY was used.

## Reproducibility checks

Before each study run, execute:

```bash
cargo test --test canonical --test documentation
sh docs/examples.sh
```

These checks establish that the task wording and copyable examples match the
binary under study. They do not substitute for participant evidence.
