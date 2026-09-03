# Tar migration map

`xc` writes open tar-family archives. A tar reader can consume the tar stream
inside `tar`, `tar.gz`, `tar.bz2`, and `tar.xz` files created by `xc`; the
container is not proprietary. The table uses the intent-first commands where
they cover the job, and retains legacy xc spellings only for advanced controls
that have not moved onto those subcommands yet. Run `sh docs/examples.sh` for a
no-dependency smoke test of the core pack/list/check/unpack path.

## Common recipes

| Tar recipe | Current xc command | Intentional difference |
|---|---|---|
| `tar -cf project.tar project/` | `xc pack project project.tar` | xc validates the source walk and publishes atomically. |
| `tar -czf project.tar.gz project/` | `xc pack project project.tar.gz` | The suffix constrains gzip; profiles select compatible settings. |
| `tar -cJf project.tar.xz project/` | `xc pack project project.tar.xz` | xc uses its native streaming writer and refuses a destination collision unless `--force` is explicit. |
| `tar -cjf project.tar.bz2 project/` | `xc pack project project.tar.bz2` | bzip2 levels are 1–9; xc warns/clamps outside that range. |
| `tar --zstd -cf project.tar.zst project/` | `xc pack project project.tar.zst` | `--profile`, `--level`, and `--threads` replace tar's option cluster. |
| `tar -tf project.tar` | `xc list project.tar` | xc validates the archive while listing and has `--format long`/`json` output. |
| `tar -tvf project.tar` | `xc list --format long project.tar` | The long columns are xc's stable presentation, not byte-for-byte GNU tar output. |
| `tar -xf project.tar` | `xc unpack project.tar` | With no `--output`, a lone top-level folder is restored as itself (`project/`); multiple tops or a lone file use an isolated directory named after the archive. `--output` and `--here` are always literal. |
| `tar -xf project.tar -C restore` | `xc unpack project.tar --output restore` | Restore is staged and keeps existing paths by default; `--in-place` is the explicit direct-write escape hatch. |
| `tar -xzf project.tar.gz -C restore` | `xc unpack project.tar.gz --output restore` | Format is detected from magic bytes first, then the suffix. |
| `tar -W -f project.tar` | `xc check project.tar` | Check fully decodes and validates, but does not compare files with the filesystem. |
| `tar --exclude='*.o' -cf project.tar project/` | `xc pack project --output project.tar --exclude '*.o'` | A successful create is complete unless `--allow-partial` is explicitly requested. |
| `tar -X excludes.txt -cf project.tar project/` | `xc pack project --output project.tar --exclude-from excludes.txt` | Exclude-file parsing follows xc's documented glob rules. |
| `tar -C src -cf ../project.tar project/` | `xc pack -C src project --output ../project.tar` | `-C` is applied before resolving subsequent paths, matching the documented xc path model. |
| `tar -T files.txt -cf project.tar` | `xc pack --files-from files.txt --output project.tar` | Use `--verbatim-files-from` for literal records and `--null` for NUL-delimited records. |
| `tar -cf - project/ \| ssh host tar -xf - -C /restore` | `xc --format tar project - \| ssh host 'xc -x --format tar - /restore'` | Stream output is not atomic; ZIP/7z cannot use stdout because they require seekable output. |
| `tar -xf project.tar project/config.yml -C restore` | `xc -x --member project/config.yml project.tar restore` | xc validates the full archive before selective materialization. |
| `tar -xf project.tar project/config.yml -C restore` | `xc unpack project.tar --only project/config.yml` | Same validation; exact names fail before any write when missing, and globs like `'project/*.yml'` work too. |
| `tar -xOf project.tar project/config.yml` | `xc cat project.tar project/config.yml` | Member bytes go to stdout; diagnostics stay on stderr. Exactly one file member; directories and multi-member reads are usage errors pointing at `--only`. |
| `tar -xf project.tar --strip-components=1 -C restore` | `xc unpack project.tar --output restore --strip-components 1` | Unsafe paths and link escapes are still rejected after stripping. |
| `tar -cf project.tar project/ --owner=0 --group=0` | `xc pack project --output project.tar` | xc does not provide tar's arbitrary header-rewrite switches; portable metadata is recorded according to the format contract. |
| `tar -xpf project.tar --same-owner` | `xc unpack project.tar --output restore --preserve ownership` | Ownership restoration is explicit and can fail when the OS rejects the change; it is not attempted by default. |

## Differences to plan for

- `xc` is not a drop-in parser for tar's short-option clusters. Translate the
  task to a command above instead of pasting `-czf`, `-xOf`, or `--same-owner`.
- Extraction defaults to `--keep-existing`, uses a staging directory, and exits
  with code 2 for permitted conflicts. GNU tar commonly writes in place and may
  overwrite depending on its flags.
- `xc` rejects unsafe absolute/parent paths and escaping links during validation.
  A tar command that happens to accept such an archive is not equivalent.
- Selective restore still performs complete validation. It is safer, but can do
  more work than a tar command that stops after finding one member.
- `tar -O` streaming of several members at once, incremental tar snapshots, arbitrary header
  rewriting, and tar's full option language are not implemented. (`xc cat` covers the single-member case.) Keep tar for
  those workflows until a specific xc feature is added and documented.

## Release-gate evidence

The A47 conformance/usability gate still needs an external-tool fixture run and
participant results. The repeatable task definition, success rule, and
aggregate-only data policy live in [the usability study protocol](usability-study.md).
This documentation does not claim those release-gate results. The current
repository's archive tests cover the implemented formats and safety policies,
while first-use completion evidence must be collected before release.
