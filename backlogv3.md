# xc — backlog v3: why xc instead of tar

Stories that answer one question, asked by someone who already has `tar` and
has no complaint about the archives it writes:

> **Why should I reach for `xc`?**

The answer this backlog builds is not "smaller archives" or "faster codecs";
[BENCHMARKS-FREYA.md](BENCHMARKS-FREYA.md) shows those margins are thin and
sometimes negative. The answer is **quality of life**: you can see what is
happening, the common thing is the easy thing, mistakes are cheap, and the tool
tells you what it did. `tar` is a 1979 interface that is silent for ten
minutes and then prints nothing on success. Every story here is a place where
`xc` can be visibly, testably kinder, without giving up archive
interoperability or the safety contracts from [backlogv2.md](backlogv2.md).

Format coverage, backup workflows, and codec tuning stay where they are
(backlogv2, [SHIP-BACKLOG.md](SHIP-BACKLOG.md), [backlog.md](backlog.md)).
This backlog owns the terminal experience and the first ten minutes.

## Starting point (as of 2026-09-02)

The E0 stories in backlogv2 (A41–A46) landed the vocabulary: `pack`, `unpack`,
`check`, `list`, `info`; derived destinations; profiles with `--explain`;
receipts with a next command; errors that name the archive (S9). That is the
foundation. It is not yet the reason to switch.

Everything below was reproduced on this checkout with `target/release/xc`
under a real pseudo-terminal (`TERM=xterm-256color`, 120 columns), on a
775 MiB / 3,027-entry fixture unless noted. n=1; the times are there to show
proportions, not to be benchmarks.

### What a user sees today

**Pack.** The only live feedback is an indeterminate spinner:

```
⠁  Compressing 48.00 KiB input → 0 B archive (0.0%) | huge/a/f1.txt   | 00:00:00
```

- The `(0.0%)` is the *compression ratio*. It sits where every other tool puts
  percent complete, and it reads as "0% done" for the first several seconds.
- No percent, no ETA, no entry count. The pack path streams without a prior
  walk (`create_streaming` in [tar.rs](src/archive/tar.rs)), so nothing knows
  the total.
- No preflight line. `unpack` and `check` print `plan: …` first; `pack` does
  not, so a derived destination is first seen in the receipt. With two or more
  sources the derived name is the **current directory's name**
  (`xc pack photos/ junk/` in `~/ux` writes `ux.tar.zst`), silently.
- With `TERM` unset, the spinner is not shown at all. Nothing is printed until
  the receipt. This is the `console` crate's dumb-terminal rule, not a decision
  `xc` made.

**Unpack.** Same spinner, prefix `Restoring`. A plan line names the
destination and the conflict policy, which is good. Then:

```
$ xc pack photos/ && mv photos photos-src && xc unpack photos.tar.zst
$ find photos
photos
photos/photos
photos/photos/a.jpg
```

The isolated destination is named after the archive, and the archive's single
top-level directory is named the same thing. The default restore of the
default pack lands one level deeper than where it started. This is the
`aunpack` problem, and it is the first thing a tar user will notice.

**Check and info.** Silent. `xc check` on the fixture printed its plan line,
then nothing for five to six seconds, then the receipt. `xc info` decoded
600 MiB for 1.9 s with no output at all and then printed the table.

| command on the 775 MiB fixture | live feedback | wall |
| --- | --- | --- |
| `xc pack huge/` | spinner, no total | 1.3 s |
| `xc unpack huge.tar.zst --output huge-r` | spinner, no total | 5.1 s |
| `xc check huge.tar.zst` | none | 5.4–6.1 s |
| `xc info huge.tar.zst` | none | 1.9 s |

(`check` being slower than `unpack` on the same bytes is a separate question
for the benchmark backlog. It matters here only because `check` is the
`next:` command every receipt recommends.)

**Interrupt.** Ctrl-C during a pack removes the partial archive and exits
130. Ctrl-C during an unpack discards the staging tree and exits 130. Both are
correct, and both print **nothing** — not even a newline after the spinner in
the pack case. A user cannot tell the difference between "cleaned up" and
"killed mid-write" without running `ls`.

**Archives tar users actually have.**

```
$ tar -C photos -cf bomb.tar .          # the most common tar idiom there is
$ xc unpack bomb.tar
xc: refusing to extract './': empty path
$ echo $?
4
```

The root `./` directory entry is rejected by `sanitize_member`
([sanitize.rs:172](src/archive/sanitize.rs:172)), and the whole restore fails
with the *corrupt archive* exit code. `xc list`, `xc check`, and `xc info` fail
the same way, so the archive cannot even be looked at. System `tar` restores
it. Same result for `tar -czf` output. Meanwhile a Finder zip
restores `__MACOSX/` and every `._*` sidecar, and `xc pack` happily includes
`.DS_Store`, `.git/`, and `node_modules/`.

**Mistakes.**

```
$ xc unpakc photos.tar.zst
xc: unpakc: No such file or directory (os error 2)      # exit 3

$ xc -czf x.tgz photos
error: unexpected argument '-z' found
  tip: to pass '-z' as a value, use '-- -z'

$ xc pack 'my photos/'          # second time
… or run `xc pack my photos/ --output my photos.tar.zst`   # not copyable
```

A typo'd subcommand falls through to the classic surface and becomes a pack of
a nonexistent file. A pasted tar cluster gets clap's stock error instead of
the translation A45 promised. Suggested commands are not shell-quoted, which
A45's acceptance also promised.

**Help.** Bare `xc` prints the job list followed by 60 option lines from the
classic surface. A46 asked for five jobs with one example each; that page
exists as `xc help examples`, one level down.

**Listing.** `xc list --format long` is tab-separated octal modes, numeric
uid/gid, and epoch seconds. There is no human long listing, no tree view, and
no summary line.

**Tests.** No test exercises a terminal. `grep -l progress tests/*.rs` is
empty. Everything above about the spinner is unpinned.

### What already works and must not regress

- Derived destinations refuse to overwrite; `--force` only applies to a name
  the user typed (`derived_pack_collision_fails_before_writing`).
- Self-inclusion is caught: `xc pack . ./self.tar.zst` refuses.
- Truncated and damaged archives are distinguished and named (S9).
- Member names and archive-derived bytes are escaped before printing
  (`safe_message`).
- stdout carries only data; everything else is stderr (A18).
- Interrupt cleanup is real, and covered by fault tests (A2).

## What "worth switching" means

The v3 gate is satisfied when the P0 and P1 stories are complete and a tar
user can say each of these truthfully after ten minutes:

1. **I could see it working.** Every command that runs longer than a second
   shows what phase it is in, how far along, and when it will finish, and does
   so in a way that survives narrow terminals, `NO_COLOR`, redirected stderr,
   CI logs, and a missing `TERM`.
2. **It landed where I expected.** The default restore of the default pack
   puts `photos/` back as `photos/`, archives made by `tar -cf x.tar .`
   restore, and the plan line said where things would go before they went.
3. **It told me what it did.** Receipts carry the size before and after, the
   ratio, the entry count, and the elapsed time. An interrupt says what was
   removed and what was left alone.
4. **My mistakes cost one edit.** A typo'd subcommand, a pasted tar cluster, a
   path with a space, and a destination that already exists each produce one
   copyable command that works.
5. **I did not need the manual.** Bare `xc` is the five-job page. Selective
   restore and `tar -O` have job-surface spellings. The junk I never wanted
   in an archive is reported, and kept out on request.
6. **Someone checked.** Terminal output is snapshot-tested under a real pty,
   the ten-minute script runs in CI, and the usability protocol has been run
   with the progress and interrupt tasks added.

Priority is part of the story ID: P0 is a defect a tar user hits in the first
session, P1 blocks the v3 gate, P2 is depth. Sizes are S / M / L. IDs are
stable; order is in *Delivery slices*.

---

## E0 — Progress you can read

`tar` shows nothing. `pv` shows bytes. Neither shows *how far through the job*
you are. This epic makes `xc`'s progress the first thing a demo screenshot
shows, and makes every number on that line mean what it looks like it means.

### U1 — Determinate progress for pack · P1 · M · Done (2026-09-02, cost gate missed)

**As a** user packing something big
**I want** a percentage and an ETA
**so that** I can decide whether to wait, go for coffee, or cancel.

Today the pack path streams without walking first, so the bar has no total.
Walking first would give a total but costs a second traversal on
metadata-heavy trees (S3 made the walk cheap; it did not make it free). Do
neither by default: **count in the background and promote the bar when the
count arrives.** Most trees finish counting within the first second, and the
bar goes from spinner to `[####------] 41%` in place. Trees that do not
finish counting stay indeterminate, and that is honest.

Acceptance:

- A background walk (stat only, same `WalkOptions` as the real walk so
  excludes agree) publishes logical bytes and entry count; the bar becomes
  determinate the moment it completes, and never regresses to indeterminate
- Percent is by logical bytes, with entries as a secondary counter
  (`1,204 / 3,027 files`) — bytes alone mislead on many-small trees, entries
  alone mislead on few-large
- ETA appears only once it is worth showing: after ≥ 2 s of work, ≥ 5%
  progress, and a stable rate; rendered as `about 40 s left`, never as
  `00:00:39` false precision
- The background count is cancelled if the job finishes first, and the
  `split` corpus pack shows ≤ 2% wall-clock cost with the bar on and 0% with
  it off (S6's bookkeeping-is-free rule extends to the counter)
- `--files-from`, stdin sources, and `--exclude-from` all feed the same
  counter, or the bar stays indeterminate with a stated reason in `--explain`
- Multi-source packs count all sources

Depends: U5.

**Done (2026-09-02)**, out of order: U5's flag surface was built alongside it
rather than first, because `--noprogress` was the requested entry point. See
U5 for what of it landed.

- ~~Background walk publishes logical bytes and entry count; the bar becomes
  determinate the moment it completes, and never regresses~~ done. Promotion is
  one-way by construction: `total` is cached the first time it is observed.
- ~~Percent by logical bytes, entries as a secondary counter~~ done, and the
  message is ordered so the parts that matter survive a narrow terminal —
  `{done} / {total}  {eta}  {n} / {m} files`, truncated from the right.
- ~~ETA only once it is worth showing~~ done: two seconds, 5%, and a rate.
  "Stable" is the run average rather than an instantaneous rate — averaging
  *is* the smoothing, and an instantaneous rate on many small files swings
  between a big file and a directory. Rounded to 5 s so it stops flickering.
- **`split` shows ≤ 2% cost with the bar on — NOT met, measured at +5.2%.**
  The count is cancelled if the job finishes first, and `--noprogress` costs
  **0%** as required. The 5.2% is the background walk itself: counting 391,845
  files is a second traversal of the tree, and that is the price of the
  "promote when ready" design chosen over a time-capped walk. On corpora of
  fewer, larger files it is unmeasurable against page-cache noise. Recorded in
  the README so the trade is visible, with `--noprogress` named as the way out.

  Two render costs were found and fixed on the way, both worth keeping in mind
  for U2. Forcing the bar off a terminal wrote **117 MB** of redraws into the
  pipe — indicatif's own stderr target rate-limits, `term_like` does not unless
  given an explicit hz. And the bar still cost **+27.7%** after that, because
  indicatif rate-limits the *draw*, not the work of composing what it draws:
  `refresh` ran two `HumanBytes` and a `format!` on every read chunk and every
  member. Throttling composition to the same 20 Hz took it to +5.2%. That is
  S6's lesson reappearing on the enabled path.
- **`--files-from`, stdin sources and `--exclude-from`: not addressed.** The
  counter takes the same `WalkOptions` as the real walk, so `--exclude` and
  `--exclude-from` agree; `--files-from` and stdin sources are untested and
  `--explain` does not yet state a reason when the bar will stay indeterminate.
- ~~Multi-source packs count all sources~~ done — the counter is handed the
  same `sources` slice the pack walks.

### U2 — Determinate progress for unpack, check, and info · P1 · S · Done (2026-09-02)

**As a** user restoring or verifying an archive
**I want** the same percentage and ETA
**so that** a six-second silence is not a hang.

The total is already known: it is the size of the file on disk (or the sum of
volume parts). Position is compressed bytes consumed *before* the decoder,
which is exactly what a `ProgressReader` on the archive handle measures.

Acceptance:

- `unpack`, `check`, `info`, and `list --format long` show a determinate bar
  by compressed bytes read; stdin archives show bytes and a spinner
- Restored entries and logical bytes are the secondary counters on unpack,
  so a 100% bar with the last file still copying is not a lie
- `info`'s full-decode pass shows the bar; the table prints after it
- `list` to a TTY shows no bar (the names *are* the progress); `list --format
  json` never shows one
- Multi-volume archives report position across the set, not per part
- The 7z path, which already has phases, uses the same display

Depends: U5.

**Done (2026-09-02).** The premise held exactly: the total is free, so this
cost **+1.2% CPU** on a 391,845-file restore where U1's background walk cost
+5.2%. `--noprogress` is 0%. That contrast is the story of the epic — a total
you already have is nearly free to show; one you have to go and find is not.

- ~~`unpack`, `check` and `info` show a determinate bar by compressed bytes
  read; stdin shows a spinner~~ done. `open_measured` wraps the archive handle
  before the decoder, so the percentage is honest for every codec, and stdin
  has no length to wrap so it stays a spinner.
- ~~Restored entries are a secondary counter~~ done. The read paths know the
  byte total but not the member count until the end, so entries render as a
  tally (`1,204 files`) rather than a fraction — a denominator would have to be
  invented.
- ~~`info`'s full-decode pass shows the bar; the table prints after it~~ done.
- ~~`list` to a TTY shows no bar; `list --format json` never shows one~~ done,
  both resolved to `off` before the renderer is built. **`list --format long`
  showing a determinate bar is not implemented** — on a terminal the two rules
  collide, and "the names are the progress" is the better one.
- ~~Multi-volume archives report position across the set~~ done by
  construction: a volume set is spooled to one temporary file before `open`
  measures it, so the size is the whole set.
- **The 7z and ZIP paths do not use this display.** Both take a spooled *path*
  and reopen it themselves rather than consuming the reader `open` returns, so
  there is no handle to wrap. They keep the old spinner.

One defect found and fixed here that U1 shipped with: the bar's message is
composed at 20 Hz, so the persisted final line was whatever had been drawn up
to 50 ms earlier — a finished 100% bar beside a byte count plainly short of the
total. `Drop` now forces one last frame past the throttle.

`Progress::spinner` had also still been gated on `is_terminal()` rather than
the mode, so `--progress` did nothing at all on the read paths until the two
constructors were merged onto one builder. That merge is U5's "one renderer",
arriving because U2 could not work without it.

### U3 — Numbers that mean what they look like they mean · P0 · S · Done (2026-09-03)

**As a** user reading the progress line
**I want** `%` to mean percent complete
**so that** I do not think a 60% ratio is a job that is 60% done.

The current line prints the compression ratio in parentheses as a
percentage. It is the most prominent number on the line and it is the wrong
one. Fix this before U1 ships a real percentage next to it.

Acceptance:

- The ratio is rendered as `→ 572 MiB (75% of input)` or `1.33×`, and never as
  a bare `(nn.n%)`; only percent-complete is ever a bare percentage
- While the total is unknown the line shows `763 MiB read`, not `0.0%`
- The current member name is on the right, truncated from the left with `…`
  so the file name (not the directory prefix) survives narrow widths
- The elapsed clock stays; `00:00:00` for sub-second jobs is replaced by the
  receipt, which already has the precise figure
- The final frame stays in scrollback and matches the receipt's totals

**Done (2026-09-03).** The line now reads

```
Compressing [############]  25% 17.38 MiB / 68.50 MiB  about 35 s left  …number-1.bin
Compressing 68.50 MiB  → 10.03 MiB (14% of input)  2 files | 00:00:44
```

- ~~The ratio is never a bare `(nn.n%)`~~ done: `→ 10.03 MiB (14% of input)`,
  and the `(—)` placeholder is gone with it. Pinned by a test that walks every
  frame and requires each `%` to be either the bar's percent-complete or
  followed by `of input`.
- ~~While the total is unknown the line shows `763 MiB read`~~ done.
- ~~The member name is truncated from the left so the file name survives~~
  done — `…number-1.bin`, not `a-very-long-directory/…`. **This needed the bar
  to shrink from 24 columns to 12 to be visible at all**: at 80 columns a
  24-wide bar leaves a 24-character message budget, which
  `878.91 KiB / 878.91 KiB` fills on its own. That is U5's "the bar shrinks
  first" arriving because U3 could not be observed without it.
- ~~The elapsed clock stays~~ unchanged; sub-second jobs still render
  `00:00:00` there, and the receipt carries the precise figure. *(U4 changed
  that figure's spelling from `50.0 ms` to `50 ms`: the receipt now formats
  its own elapsed time rather than borrowing `--stats`'s, because three
  decimals on a five-second restore claim a precision the measurement never
  had. A sub-second job reports milliseconds for the same reason `0.00 s`
  would have been wrong — it reads as "nothing happened".)*
- ~~The final frame stays in scrollback and matches the receipt's totals~~
  done, and this took a change of shape rather than of wording. A completed bar
  spends 24 columns saying "100%" and repeats `x / x`; the persisted frame now
  drops the bar entirely and spends the width on the totals. A test asserts the
  figure equals the archive on disk.

**The member-name budget is a fixed 14 characters**, not computed from the
terminal. `{wide_msg}` truncates from the right, so a generous budget just
hands indicatif a long string whose tail — the part U3 wants — gets cut. Sizing
it from the real width is width-aware layout, which stays with U5.

*Also updated U2's test.* It asserted the final frame ended `100%  x / x`,
which this story deliberately replaced. Rewritten to assert what it was there
to protect: that the persisted figure is the whole archive rather than a
throttled sample of it.

### U4 — Receipts with the numbers a human wants · P1 · S · Done (2026-09-03)

**As a** user who just packed or restored something
**I want** the receipt to say how big, how small, how many, how long
**so that** I do not run `ls -l` and `xc info` to find out what just happened.

Today: `complete: packed huge.tar.zst (572.35 MiB, 1.297 s)`. The input size,
ratio, and entry count are known at that moment and not printed.

Acceptance:

- ~~Pack: `packed huge.tar.zst — 763 MiB → 572 MiB (75%, 1.33×), 3,027
  entries, 1.3 s`~~ done. The logical size does come from the write path, and
  it never needed the background counter: every create path already computed
  `summarize_walked` and then **threw it away unless `--stats` was passed**.
  Making it unconditional cost nothing measurable (interleaved A/B on an
  8,000-file corpus: pack 0.24 s both arms) because it is an in-memory fold
  over metadata the walk already held — zero syscalls.
- ~~Unpack: `restored 3,027 entries (763 MiB) to huge-r/ in 5.1 s`, plus
  `N kept (existing)` and `N skipped`~~ done. Kept members are tallied
  **separately from `skipped`** and subtracted out of it: both counters were
  the same number, and reporting `8 kept` beside `8 skipped` would have named
  the same eight members twice.
- ~~Check: `checked huge.tar.zst — 3,027 entries, 763 MiB, 5.4 s, no
  problems`~~ done. Entry counts exclude xc's own manifest and signature
  members — they are bookkeeping, not what the caller put in.
- Pack prints a preflight line — done: `plan: pack 1 source → three.tar.zst
  [tar+zstd; complete-or-fail]`, with correct pluralization. **The two
  labelling details in the example are not met and belong to U19**: the
  profile word (`balanced`) and the derived-name clause (`named after the
  current directory`) are both facts of the `pack` surface that do not survive
  its re-entry into classic argv, so neither reaches the receipt layer. U19
  already owns the derived-name rule and is next in this slice.
- ~~`-q` suppresses the receipt; non-TTY prints it; JSON modes unchanged~~
  done, and this is the change with the widest blast radius: receipts were
  gated on `stderr().is_terminal()`, so a redirected run printed nothing.
- ~~`--stats` output stays as it is~~ unchanged.

**Two tests had to be retargeted, and both were asserting a proxy rather than
the thing they protected.** `noprogress_silences_the_display_but_not_the_output`
tested for a `%` as evidence a bar had drawn — but the receipt now reports the
ratio as a percentage, so it tests for `\r` and `ESC` instead, and additionally
asserts the receipt *survives*. `noprogress_leaves_read_commands_byte_silent`
asserted stderr was empty on read commands; that was true only because the
receipt was TTY-gated. Byte-silence is `-q`'s contract, not `--noprogress`'s,
so it now checks both flags for what each actually promises.

`xc info` and the `xc list` subcommand write their whole result to stdout and
reach no receipt, so they carry no `-q` — the classic `-l` spelling does both.
Worth knowing before U19 touches these surfaces; it is the same family as S25.

*Deleted a test rather than updating it.* `receipt_formats_elapsed_time_without_
member_names` built the expected string with the same calls the assertion then
compared it against, so it could not fail. Replaced with unit tests of
`fmt_count`, `fmt_elapsed`, and `fmt_saving` that pin real boundaries —
including that an archive larger than its input reports growth instead of
clamping to 100%.

### U5 — One progress renderer, four modes · P1 · M · Partly done (2026-09-02)

**As a** user on a narrow terminal, in CI, with a screen reader, or with `TERM`
unset
**I want** progress that degrades on purpose
**so that** the tool is never silent by accident.

Acceptance:

- `--progress {auto,bar,plain,off}` on every job command; `-q` implies `off`;
  `auto` picks `bar` on a TTY, `plain` when stderr is not a TTY *and* the job
  exceeds 2 s, `off` otherwise
- `plain` prints one line at each 10% or every 5 s, whichever is later:
  `xc: 40%  312 MiB / 775 MiB  2.1 GiB/s  about 1 s left`, and nothing
  else — CI logs and screen readers get a sentence, not a redraw
- `TERM` unset or `dumb` selects `plain`, not silence; this is the case the
  starting-point capture hit
- Width is honored down to 40 columns: the bar shrinks first, then the member
  name, then the rate; the percent and ETA are the last to go
- `NO_COLOR` and a non-UTF-8 locale are honored (ASCII bar and spinner)
- Warnings and `-v` entry lines print above the bar without tearing it, on
  every path, including extraction's verbose mode which today disables the
  spinner instead
- Bar redraw is rate-limited so U1's counter cannot cost more than S6 allowed

**Partly done (2026-09-02).** The mode selection and the four renderers exist,
because U1 needed somewhere to draw. What is left is the degradation detail
this story is really about.

- ~~`--progress {auto,bar,plain,off}`; `-q` implies `off`; `auto` picks `bar`
  on a TTY, `plain` off it~~ done, on every surface that carries `--quiet`.
  `--noprogress` is an alias for `off`, and pairing it with a different mode is
  refused as a contradiction rather than resolved by precedence. "`off`
  otherwise" is achieved differently than written: `plain` withholds its first
  line for two seconds, so a short redirected job prints nothing without
  needing a separate mode decision.
- ~~`plain` prints one line at each 10% or every 5 s, whichever is later~~
  done — **without the rate**. It reads `xc: 40%  312 MiB / 775 MiB  about 1 s
  left`; the `2.1 GiB/s` term is not implemented.
- ~~`TERM` unset or `dumb` selects `plain`, not silence~~ done, and it needed
  doing explicitly: indicatif's draw target silently becomes `hidden` on a dumb
  terminal, so `auto` resolved to a bar that rendered nothing — reproducing the
  exact defect this bullet was written about.
- **Width is honored down to 40 columns — not done.** The message is *ordered*
  so the important parts survive truncation, but nothing shrinks the bar first,
  and the forced-bar draw target assumes 80 columns because it has no terminal
  to ask.
- **`NO_COLOR` and a non-UTF-8 locale — half done.** `NO_COLOR` is honored, as
  before. The ASCII fallback for a non-UTF-8 locale is not implemented.
- **Warnings and `-v` lines print above the bar without tearing, on every
  path — not done.** Extraction still disables its spinner under `--verbose`
  rather than printing through the renderer. One related defect *was* fixed:
  `ProgressBar::hidden()` swallows `println`, so `-v` printed nothing at all
  off a terminal once `auto` began resolving to `plain`.
- ~~Bar redraw is rate-limited so U1's counter cannot cost more than S6
  allowed~~ done — see U1 for the 27.7% → 5.2% this was worth.

*Updated during U2.* The two constructors are now one `build`, so there really
is a single renderer: `--progress` had been ignored entirely on the read paths,
which were still gated on `is_terminal()`. The `-v` step-down from `bar` to
`plain` is deliberate and narrow — several extraction paths `eprintln!`
straight to stderr, and those would tear a redrawing bar. Routing them through
the renderer is still the open item.

### U6 — Interrupts say what happened · P1 · S

**As a** user who pressed Ctrl-C
**I want** one line saying what was removed and what was left alone
**so that** I do not have to check.

Today both paths exit 130 silently; the pack path does not even end the
spinner's line.

Acceptance:

- Pack: `xc: interrupted after 0.8 s — huge-int.tar.zst was not written
  (partial file removed)`; with `--remove` the sources are named as kept
- Unpack: `xc: interrupted — huge-int/ was not created (staging removed)`;
  `--in-place`: `… stopped after 1,204 of 3,027 entries; huge-int/ is
  incomplete`, listing the count because the promise is different
- Ctrl-C during commit prints `finishing the commit; press Ctrl-C again to
  abandon it` rather than appearing to ignore the key; a second Ctrl-C
  abandons and reports the state as above
- The message goes through the progress renderer so it lands below a
  finished bar, and is printed even under `plain`
- Exit stays 130; `-q` prints only the one line; the existing fault tests
  (A2) gain an assertion on the message

### U7 — Terminal snapshot tests · P1 · M

**As a** maintainer
**I want** the progress line, receipts, and interrupt messages pinned
**so that** U1–U6 cannot silently regress the way the spinner silently hid.

Acceptance:

- A `tests/tty.rs` harness runs `xc` under a real pty (a dev-dependency on a
  pty crate, or `script(1)` where available) with controlled `TERM`, width,
  and `NO_COLOR`, and captures raw bytes
- Snapshots cover: final bar frame and receipt for pack/unpack/check/info at
  120 and 50 columns; `plain` output on a redirected stderr; `TERM` unset;
  `NO_COLOR`; a warning printed mid-bar; SIGINT at three points (during
  scan, during write, during commit); a member name containing escape bytes
- Frames are normalized (elapsed, rate, and ETA masked) before comparison so
  the tests are not timing-flaky; the *structure* is asserted, not the clock
- Non-TTY runs of every job are asserted byte-exact on stderr, so `plain`
  cannot leak into scripts that expect silence under 2 s

---

## E1 — Restores that land where you expect

Everything in this epic is a place where a tar user does the obvious thing and
`xc` does something they did not expect. Each is one moment of doubt, and
doubt is why people go back to tar.

### U8 — Archives made with `tar -cf x.tar .` restore · P0 · S

**As a** user with an existing tar archive
**I want** `xc unpack` to handle a root `./` entry
**so that** the most common tar idiom does not fail with "corrupt archive".

Acceptance:

- A member named `./`, `.`, or `` (after stripping `./` prefixes) that is a
  directory is treated as the destination root: its metadata (mtime, mode)
  may be applied to the destination directory under the existing metadata
  policy, and nothing else happens
- Members named `./a/b` restore as `a/b`; this already works via
  `Component::CurDir`, and gains a test alongside the root case
- A *file* named `.` is still refused with the existing unsafe-path error
- `check`, `list`, `info`, and both CLI surfaces agree; the exit code for the
  fixture becomes 0
- Fixtures: `tar -C d -cf x.tar .` from GNU tar and bsdtar, the same via
  `-z`, and a 7z/zip with a `./` entry if either tool can produce one

### U9 — The default restore puts `photos/` back as `photos/` · P0 · M

**As a** user who ran `xc pack photos/` and then `xc unpack photos.tar.zst`
**I want** to get `photos/` back
**so that** I do not get `photos/photos/`.

This is the `aunpack` rule: if an archive has exactly one top-level entry and
it is a directory, restoring "into an isolated directory named after the
archive" and "restoring that directory as itself" are the same thing, and the
second is what people mean. The isolated-directory contract from A42 exists
to protect against tarbombs; it should not tax the well-formed case.

Acceptance:

- For a *derived* destination only: if the archive's top level is a single
  directory, that directory becomes the destination (`photos.tar.zst` →
  `photos/`), and the plan line says so:
  `plan: unpack photos.tar.zst → photos/ (the archive's one top-level folder)`
- A single top-level directory whose name differs from the archive stem
  (`backup-2026.tar.zst` containing `photos/`) restores as `photos/`, and the
  plan line names it — the archive stem is not imposed on the content
- Multiple top-level entries, or a single top-level *file*, keep the isolated
  directory named after the archive, exactly as today
- `--output DIR` and `--here` are literal, as they are now; the smart rule
  applies only when `xc` chose the name, because that is the only case where
  it can be wrong about what the user wanted
- The decision requires the archive's top-level listing before materializing,
  which the validate-before-write pass (A3) already has; no second decode
- `--dry-run` prints the same plan line; `unpack --json` gains a
  `destination_rule` field
- The usability-study task 4 wording ("restore it without reusing the
  existing directory") and the tar-migration table are updated to the
  behaviour that ships

Depends: U8.

### U10 — A taken destination offers the free one · P1 · S

**As a** user whose `photos/` still exists
**I want** `xc unpack photos.tar.zst` to offer `photos-2/`
**so that** the safe default is one keypress, not a retyped command.

Today the collision error already computes `photos-2` and prints it inside a
suggestion. A new empty directory is the one write that cannot destroy
anything, so an interactive prompt does not violate "never guess when the
guess could write to disk".

Acceptance:

- On a TTY: `photos/ already exists — restore to photos-2/ instead? [Y/n]`;
  `Y` proceeds with the plan line updated; `n` exits 1 with the existing
  message
- Not on a TTY, or with `-q`: unchanged error and exit 1, so scripts cannot
  be surprised
- `--output` collisions are not prompted; the user named it, so the message
  stands
- The same rule for `pack`'s derived collision: `photos.tar.zst exists —
  write photos-2.tar.zst instead? [Y/n]`; `--force` is never offered by the
  prompt, only by the error text, as today
- The prompt reads from the terminal, not stdin, so `xc unpack a.tar.zst <
  list` and piped invocations stay non-interactive

### U11 — Restore one thing, or read it, without the classic surface · P1 · M

**As a** user who wants one file out of an archive
**I want** to say so on the job surface
**so that** the migration table's "expert-but-copyable" recipe is just a
recipe.

Today: `xc -x --member photos/config.yml photos.tar.zst restore`, and `tar -O`
has no equivalent at all.

Acceptance:

- `xc unpack ARCHIVE --only PATH...` restores the named members (exact
  normalized names) and `--only 'photos/*.yml'` accepts the existing include
  globs; a missing exact member is an error before any write, as A13 requires
- `xc cat ARCHIVE MEMBER` writes one member's bytes to stdout with the A18
  stream contract (diagnostics to stderr); two members or a directory is a
  usage error that names `--only`
- `xc unpack --only` uses the smart destination rule from U9 and reports
  `restored 1 of 3,027 entries` in the receipt
- Both are in `xc help examples`, the migration table, and the fish/zsh/bash
  completions with member-name completion where the shell supports it
- The classic `--member` spelling keeps working and the docs map it

Depends: U9.

### U12 — Junk you never wanted · P1 · M

**As a** user packing a folder or opening a Finder zip
**I want** `.DS_Store`, `__MACOSX/`, `._*`, `Thumbs.db`, and `desktop.ini`
handled
**so that** the archive I send is not embarrassing and the one I receive is
not cluttered.

Two different contracts, deliberately. Packing junk is never the intent.
Restoring is a fidelity promise, so restore keeps everything unless told not
to, and *says* what it kept.

Acceptance:

- `pack` excludes the fixed OS-junk list by default; the receipt reports
  `left out 1 .DS_Store (--include-junk keeps them)` only when something was
  left out; `--include-junk` restores the old behaviour; `backup` never
  applies the filter (S23's fidelity rule)
- The list is short, fixed, documented, and versioned with the profile
  fixtures: `.DS_Store`, `._*` AppleDouble sidecars, `__MACOSX/`, `Thumbs.db`,
  `desktop.ini`, `.Spotlight-V100`, `.Trashes`. Not `.git`, not
  `node_modules` — those are project decisions, and `--exclude` exists
- `unpack` restores everything by default; the receipt reports `restored 6
  macOS sidecars (__MACOSX, ._*) — --no-junk drops them`; `--no-junk` skips
  the same fixed list and reports the count as skipped, not as an error
- `list` marks junk members in the human long format (U13) so the user can
  see them before deciding
- Excluded junk is visible in `--explain` and `--dry-run` as a named policy,
  because A17 says nothing is skipped invisibly
- A pack that contains *only* junk after filtering is an error naming the
  filter, not an empty archive

### U13 — A listing a person can read · P1 · S

**As a** user looking inside an archive
**I want** sizes, dates, and a tree
**so that** I do not decode octal modes and epoch seconds.

Acceptance:

- `xc list --long` (and `-l` on the job surface) prints
  `-rw-r--r--  400 KiB  2026-09-02 19:22  photos/img1.txt`, right-aligned
  sizes in the S8 style, local time, symlink targets after `→`
- `xc list --tree` prints a tree with per-directory totals; `--depth N`
  truncates it; top-level-only is `--depth 1`, which is also what U9 and U15
  print
- On a TTY, `list` ends with a summary line on stderr: `63 members, 16.2 MiB
  logical, 12.4 MiB in the archive`; not on a pipe, so `xc list | wc -l` is
  unchanged
- The current tab-separated form is renamed `--format tsv` and kept
  byte-identical; `--format long` is an alias for `tsv` for one release with
  a deprecation note, then removed
- Junk from U12 is marked in `--long` and `--tree` with a trailing `(junk)`
- Snapshot tests for every format at 120 and 50 columns, including a name
  with control bytes

### U14 — Preview before you restore · P2 · S

**As a** user about to unpack something someone sent me
**I want** to see what will land where
**so that** I can stop before it happens.

Acceptance:

- `xc unpack --dry-run` on a TTY prints the plan line, the top-level entries
  with counts and sizes (U13's `--depth 1`), the junk summary, and any
  conflicts under the current policy, each with the flag that changes it
- The same block is shown by `xc unpack` itself when stderr is a TTY and the
  archive has more than one top-level entry or any conflicts, as a preflight
  that does not wait for input — U10 owns the only prompt
- `--dry-run --json` stays the stable A17 plan, extended with the top-level
  entries

Depends: U9, U12, U13.

---

## E2 — Commands that forgive

A45 and A46 set the standard: an imperfect first command costs one edit. The
starting point shows four places where the standard is not met. This epic
closes them and removes the reason the migration table still reaches for the
classic surface.

### U15 — Suggested commands are copyable · P0 · S

**As a** user with a space in a path
**I want** the suggested command to run
**so that** the fix is a paste, not a retype.

`xc pack 'my photos/'` on a collision suggests `xc pack my photos/ --output
my photos.tar.zst`. A45's acceptance said suggestions "quote platform-valid
paths safely"; the golden tests did not include a space.

Acceptance:

- One `shell_quote` used by every suggestion: single-quotes on Unix with the
  standard `'\''` escape, `"…"` with `\"` on Windows; a path that needs no
  quoting is left bare so the common case stays clean
- Applied to: both collision messages, the missing-source suggestion, the
  ambiguous one-path readings, `--remove` refusals, U6's messages, U10's
  prompt, and `next:` lines in receipts
- Golden tests add a path with a space, a single quote, a leading `-`, and a
  non-UTF-8 byte (escaped for display, and the suggestion says so rather than
  printing a command that cannot be typed)

### U16 — A typo is a typo, not a pack · P0 · S

**As a** user who typed `unpakc`
**I want** "did you mean unpack"
**so that** I do not get "No such file or directory (os error 2)".

Any first positional that is not a known subcommand today falls into the
classic surface as a source path. The fix is a check, not a parser rewrite.

Acceptance:

- When the first argument is not an option, does not exist on disk, and is
  within edit distance 2 of a job name (`pack`, `unpack`, `check`, `list`,
  `info`, `cat`, `backup`, `restore`, `bench`, `help`), the error is `xc:
  unknown command 'unpakc' — did you mean 'unpack'?` followed by the
  suggested full command with the remaining arguments, exit 1
- A first argument that *does* exist on disk keeps the classic reading; a
  file really named `unpakc` is still packable, and the test proves it
- A pasted tar cluster (`-czf`, `-xzf`, `-xvf`, `-cvzf`, `-tf`, `-xJf`,
  `-cjf`) is recognized before clap sees it and translated:
  `xc: that is a tar flag cluster; the xc command is: xc pack photos --output
  x.tgz` — the translation table is the migration table's first ten rows,
  and the test asserts each translated command parses
- `tar`-style long options that xc does not implement (`--same-owner`, `-O`,
  `--listed-incremental`) name the migration page instead of "unexpected
  argument"

### U17 — Bare `xc` is the five-job page · P1 · S

**As a** new user
**I want** `xc` with no arguments to show me five commands
**so that** I never see sixty flags I did not ask about.

Acceptance:

- Bare `xc`, `xc help`, and `xc --help` print the job page: one line per
  job, one example each, the safe-defaults sentence, and `xc help --all` /
  `xc help <job>` pointers; it fits in 24 lines
- `xc help --all` prints today's full page; `xc <job> --help` is unchanged
- The no-subcommand *usage error* (`xc src` with no destination) keeps its
  targeted message and does not print either page
- All three come from `docs/help-source.toml` so the man page, completions,
  and `xc-help.txt` agree; `docs_generation` tests cover the new page

### U18 — One surface for the flags people actually use · P1 · M

**As a** user who learned `xc pack` and `xc unpack`
**I want** `-C`, `--strip-components`, `--exclude-from`, `--files-from`,
`--stats`, and `--threads` to work there
**so that** six of the nineteen migration recipes stop falling back to the
classic surface.

This absorbs S25: rules that live in `profile::resolve` apply to half the CLI
today.

Acceptance:

- `pack` gains `-C`, `--exclude-from`, `--files-from` (+ `--null`,
  `--verbatim-files-from`), `--stats`, `--remove`; `unpack` gains
  `--strip-components`, `--overwrite`, `--overwrite-if-newer`,
  `--fail-on-conflict`, `--in-place`, `--preserve`; each is the same
  implementation as the classic flag, reached through one resolution path
- Every rule in `profile::resolve` runs for both surfaces by construction;
  the S25 thread test is the first of a per-rule pair
- The migration table has no row whose xc column uses `-c`/`-x`/`-l`/`-t`
  spelling except the row that explains the classic surface exists
- `xc help examples` and the completions cover the new spellings

### U19 — Pack says where it is going before it goes · P1 · S

**As a** user running `xc pack a/ b/`
**I want** to see the destination before the work starts
**so that** a name derived from my current directory is not a surprise.

Folded into U4's receipt work but listed separately because it is the only
job today with no preflight at all, and the multi-source rule (current
directory's name) is the one most likely to be wrong.

Acceptance:

- `plan: pack photos/ junk/ → ux.tar.zst [tar.zst, balanced] (named after the
  current directory)` on a TTY before the bar starts; `--dry-run` prints the
  same line plus the resolved plan as today. **Half of this landed with U4**,
  which now prints `plan: pack 2 sources → ux.tar.zst [tar+zstd;
  complete-or-fail]` on a TTY. What is left is exactly the part this story was
  split out for: the profile word and the derived-name clause. Both are known
  only to the `pack` surface, which resolves them and then re-enters through
  classic argv, so carrying them to the plan line needs a channel on `Job` —
  the same trick `--progress` uses to survive that round trip
- With a derived name and more than one source, the U10 prompt style is
  used on a TTY: `write ux.tar.zst? [Y/n]`; non-TTY proceeds as today
- The line is part of the U7 snapshot set

---

## E3 — Proof

"Nicer than tar" is a claim tar users have heard before. This epic makes it
something they can check.

### U20 — The ten-minute script runs in CI · P1 · M

**As a** maintainer
**I want** the demo to be a test
**so that** the README's terminal examples are never stale.

Acceptance:

- `docs/first-ten-minutes.md` is a single narrated session: pack, watch the
  bar, read the receipt, list, check, unpack to the right place, Ctrl-C
  something, make two mistakes and paste the fixes, unpack a `tar -cf x.tar
  .` archive, unpack a Finder zip
- Each block is run under the U7 pty harness in CI with time-varying fields
  masked; the doc is generated from the captured frames, so what the reader
  sees is what the binary printed
- The README's DESCRIPTION opens with three of those captured blocks (pack
  with bar, receipt, mistake-and-fix) before the SYNOPSIS
- `documentation.rs` gains a test that every command in the script exists
  and every claim of the form "prints X" is a snapshot

Depends: U1–U6, U8, U9, U15, U16.

### U21 — Side-by-side with tar, honestly · P1 · S

**As a** tar user evaluating xc
**I want** the same job shown both ways
**so that** I can see the difference rather than read about it.

Acceptance:

- [tar-migration.md](docs/tar-migration.md) gains a "what you see" column:
  the captured stderr of `tar` and of `xc` for the five core jobs and the
  interrupt case, both truthful (tar's is usually empty, which is the point)
- The differences section adds what xc does *not* do better: `tar -O`
  streaming until U11 ships, incremental snapshots, header rewriting, and
  that `check` is currently slower than `unpack`
- Every xc command in the page is executed by `documentation.rs`

Depends: U20.

### U22 — Run the usability protocol with the new tasks · P1 · M

**As a** maintainer
**I want** participant evidence for progress, restore placement, and
interrupts
**so that** the A47 gate covers what this backlog changed.

Acceptance:

- [usability-study.md](docs/usability-study.md) adds tasks 6–8: "the archive
  is big; how far along is it and when will it finish?", "stop it; is
  anything left on disk?", "restore this archive someone sent you (it was
  made with `tar -cf x.tar .`)", and rewords task 4 for U9
- Success criteria for the new tasks are observational (participant states
  the ETA within the bar's own tolerance; states correctly whether a partial
  file exists; restore lands in one directory with no `./` error)
- The protocol is run with at least ten non-contributors, the aggregate is
  checked in beside the release evidence as A47 requires, and every
  destructive or doubtful misunderstanding becomes a story here or a test
- The A47 gate (80% first-attempt on the five core jobs) is re-measured on
  the same run; this backlog does not lower it

Depends: U20.

---

## Delivery slices

### Slice 1 — Stop the first-session defects

U8, U15, U16, U3.

Four small stories, all P0, all reproducible from the starting point in under
a minute. After this slice a tar user's existing archives restore, their typos
are caught, suggested commands paste, and the progress line no longer shows a
ratio where a percentage belongs.

### Slice 2 — Progress you can read

~~U5~~ *(partly)*, ~~U1~~, ~~U2~~, ~~U4~~, then U6, U19, then U7.

The renderer first (U5), because everything else draws through it. Unpack
before pack (U2 before U1) because its total is free. Snapshot tests last in
the slice but before anything ships, because the starting point shows what
unpinned terminal output does.

*Taken out of order 2026-09-02:* U1 landed first, with enough of U5 under it to
draw — the request was for `--noprogress`, and the flag could not be added
without deciding the whole mode surface. U2 inherits a working renderer and a
free total, so it should now be small. U7's snapshot tests are more valuable
than before, not less: there are four render modes to pin instead of one, and
the `TERM=dumb` and hidden-bar defects found during U1 were both invisible
until something actually looked at the bytes on stderr.

### Slice 3 — Restores land where you expect

U9, U10, U11, U12, U13.

U9 is the visible one; U13 is what U9, U12, and U14 print. U12's default
change (pack leaves junk out) is the one decision in this backlog that
changes an archive's contents, so it lands with its fixture version bump and
its `--explain` line, not before.

### Slice 4 — One surface

U17, U18.

After this slice the classic surface is a compatibility layer the docs
mention once.

### Slice 5 — Proof

U20, U21, U22, then U14.

### Post-v3 depth

U14 if it did not fit; a `--progress json` stream for wrappers; `xc watch`
style live listing during a long pack; Windows console (Windows Terminal vs.
conhost) snapshots once A27 has a Windows CI lane.

## Cross-cutting rules

- **Every number on screen means what it looks like it means.** A bare
  percentage is progress. A ratio says "of input" or has an `×`. An ETA is
  "about". A size uses the S8 renderer. No exceptions for "it's obvious".
- **Silence is a decision, never a default.** A job that runs more than two
  seconds shows something on every kind of stderr — bar, plain line, or a
  `-q` the user asked for. `TERM` unset is not a reason to say nothing.
- **Say it before, say it after.** Every job prints a plan line on a TTY and
  a receipt everywhere; every interrupt prints what it removed and what it
  left.
- **Smart only where xc chose.** Derived destinations may be clever (U9,
  U10, U19). A path the user typed is literal.
- **Fidelity on restore, intent on pack.** Pack may leave out what nobody
  meant to archive, visibly. Unpack restores what is there unless told
  otherwise, and reports what it restored.
- **Suggestions are commands.** If xc prints something in backticks it must
  parse, be quoted for the platform, and be asserted by a test.
- **Terminal output is pinned under a terminal.** Snapshot tests run under a
  pty, at two widths, with and without color, and non-TTY output is asserted
  byte-exact.
- **Still not proprietary.** Nothing here changes an archive's bytes except
  U12's junk filter, which is a versioned, explained, opt-out source filter
  — the tar stream stays readable by tar.
- **Not a benchmark backlog.** `check` being slow, pack thread counts, and
  codec choices belong in BENCHMARKS-BACKLOG.md. This backlog may *report*
  a duration; it does not try to shorten one.

## Explicit non-goals

- A TUI, a file browser, or a GUI; the bar is one line and a receipt
- Colour beyond the spinner and the bar; no themes, no icons
- Usage telemetry, analytics, or "did this help?" prompts, even opt-in
- Emulating tar's option language; U16 translates the ten common clusters
  and stops
- Guessing between pack and unpack for a lone argument; the ambiguity error
  from A41 stays
- Changing any default that alters an archive's *format* — U12 filters
  sources; it does not touch codecs, containers, or metadata policy
