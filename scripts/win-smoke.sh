#!/usr/bin/env bash
#
# E2-S8: does the Windows build of xc actually work?
#
# Cross-compiles xc.exe for x86_64-pc-windows-gnu with cargo-zigbuild, then
# drives it under wine: pack a fixture tree, list it, check it, unpack it into
# a fresh directory, and compare the two trees byte for byte. Repeats the round
# trip for every container that survives the trip.
#
# What this proves and what it does not:
#
#   - It proves the `cfg(windows)` source paths -- path-based staging, the
#     synthesised modes, the dense sparse answer, `GetProcessTimes` -- run and
#     produce a faithful round trip. That is the point: none of that code is
#     exercised by the macOS or Linux suites at all.
#   - It does NOT prove the MSVC build. This is the gnu/mingw target, linked by
#     zig. The `windows-latest` lane in `.github/workflows/ci.yml` is the real
#     gate, and a release is still tested on a real Windows machine.
#   - It does NOT prove RAR reading. `unrar-ng-sys` decides which Windows-only
#     translation units to compile from `cfg!(windows)` on the *host*, so a
#     cross-build from macOS drops `motw.cpp`/`isnt.cpp` and then fails to link
#     with undefined `MarkOfTheWeb::*`. The smoke binary is therefore built
#     `--no-default-features`; RAR is covered by the CI lane, where the host is
#     Windows and all of it compiles.
#   - Wine is not Windows. It shares the code paths, not the filesystem
#     semantics; a case-insensitive volume, a real ADS, or a >260-byte path
#     behaves differently on a real NTFS volume.
#
# Usage:  ./scripts/win-smoke.sh            # build and run
#         SKIP_BUILD=1 ./scripts/win-smoke.sh
set -euo pipefail

TARGET=x86_64-pc-windows-gnu
ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
EXE="$ROOT/target/$TARGET/release/xc.exe"

# Wine on macOS prints a screenful of MoltenVK/Vulkan banner to stderr before
# the program starts. Everything below reads xc's own output, so the banner has
# to go; matching on the noise rather than dropping stderr keeps xc's own
# diagnostics visible when something fails.
WINE_NOISE='^(\[mvk-|MESA|wine: |[0-9a-f]{4}:(err|fixme|warn|trace):|Application tried|libpng)'

note() { printf '\n\033[1m== %s\033[0m\n' "$*"; }
fail() { printf '\033[31mFAIL: %s\033[0m\n' "$*" >&2; exit 1; }

if [ -z "${SKIP_BUILD:-}" ]; then
  note "building xc.exe for $TARGET"
  command -v cargo-zigbuild >/dev/null || fail "cargo-zigbuild is not installed"
  command -v zig >/dev/null || fail "zig is not installed"
  (cd "$ROOT" && cargo zigbuild --release --target "$TARGET" --no-default-features)
fi
[ -x "$EXE" ] || fail "no $EXE"

command -v wine >/dev/null || fail "wine is not installed"

export WINEDEBUG="${WINEDEBUG:--all}"
# Wine brings up its Vulkan driver before the program runs, and MoltenVK then
# prints a two-hundred-line capability banner to stderr. Silencing it at the
# source is cleaner than filtering it back out.
export MVK_CONFIG_LOG_LEVEL="${MVK_CONFIG_LOG_LEVEL:-0}"
# A dedicated prefix so a developer's own wine setup is neither read nor
# written, and so the first run's prefix creation is visible rather than a
# mysterious pause.
export WINEPREFIX="${WINEPREFIX:-$ROOT/target/win-smoke-prefix}"
if [ ! -d "$WINEPREFIX" ]; then
  note "creating wine prefix at $WINEPREFIX (first run only)"
  wine wineboot --init >/dev/null 2>&1 || true
fi

WORK="$(mktemp -d "${TMPDIR:-/tmp}/xc-win-smoke.XXXXXX")"
trap 'rm -rf "$WORK"' EXIT

# `wine` resolves a unix path fine, but xc's own arguments are resolved by xc,
# so everything below runs with the working directory inside $WORK and uses
# plain relative names -- which is also the shape a user types.
xcw() {
  (cd "$WORK" && wine "$EXE" "$@" 2> >(grep -Ev "$WINE_NOISE" >&2))
}

note "seeding the fixture tree"
TREE="$WORK/tree"
mkdir -p "$TREE/sub/deeper" "$TREE/empty-dir"
printf 'hello world\n' > "$TREE/hello.txt"
printf 'nested\n' > "$TREE/sub/nested.txt"
printf 'deep\n' > "$TREE/sub/deeper/deep.txt"
: > "$TREE/zero"
printf 'na\xc3\xafve caf\xc3\xa9\n' > "$TREE/$(printf 'caf\xc3\xa9.txt')"
# Big enough that the codec actually streams rather than emitting one block,
# and compressible enough that a broken write shows up as a size mismatch.
# Written with awk rather than `yes | head`, which leaves `yes` killed by
# SIGPIPE and so fails the whole script under `set -o pipefail`.
awk 'BEGIN { for (i = 0; i < 20000; i++) print "the quick brown fox jumps over the lazy dog" }' \
  > "$TREE/big.txt"
# Random bytes: incompressible, so a codec that silently dropped data would be
# caught by the comparison rather than hidden by the ratio.
dd if=/dev/urandom of="$TREE/random.bin" bs=1024 count=256 2>/dev/null

find "$TREE" -type f | wc -l | xargs printf '  %s files\n'

ok=()
skipped=()

round_trip() {
  local label="$1" archive="$2"
  shift 2
  note "$label: pack -> list -> check -> unpack -> compare"

  if ! xcw "$@" tree "$archive"; then
    skipped+=("$label (pack failed)")
    return 0
  fi
  [ -f "$WORK/$archive" ] || { skipped+=("$label (no archive written)"); return 0; }

  # The listing has to name a member from the deepest directory: a container
  # that stored only the top level would still list "successfully".
  #
  # Collected in full before it is searched. Piping straight into `grep -q`
  # closes the pipe on the first match, and on Windows that reaches xc as
  # `ERROR_NO_DATA` (os error 233) rather than as the silent `SIGPIPE` death
  # unix gives it -- so the listing "fails" purely because the reader stopped
  # early.
  local listing
  listing="$(xcw -l "$archive")" || fail "$label: list failed"
  printf '%s' "$listing" | grep -q 'deep.txt' \
    || fail "$label: listing does not mention sub/deeper/deep.txt"

  xcw check "$archive" >/dev/null || fail "$label: check refused its own archive"

  local out="out-${label}"
  xcw -x "$archive" "$out" || fail "$label: unpack failed"

  # `diff -r` compares names and contents in both directions, so a member that
  # was dropped and a member that was invented both fail. Modes are not
  # compared: Windows synthesises them (0o644/0o755, readonly clears the write
  # bits), which is the documented behaviour, not a fault.
  diff -r "$TREE" "$WORK/$out/tree" >/dev/null \
    || fail "$label: unpacked tree differs from the original"

  printf '  %s: round trip is byte-exact\n' "$label"
  ok+=("$label")
}

# The primary case, and the one xebra defaults to.
round_trip "tar.zst" "out.tar.zst"
# The rest of the write matrix, each through its own codec or container.
round_trip "tar.gz"  "out.tar.gz"
round_trip "tar.xz"  "out.tar.xz"
round_trip "tar.bz2" "out.tar.bz2"
round_trip "tar"     "out.tar"
round_trip "zip"     "out.zip"
round_trip "7z"      "out.7z"

note "--stats reports CPU time (E2-S5: GetProcessTimes)"
stats="$(xcw --stats tree out-stats.tar.zst 2>&1 || true)"
if printf '%s' "$stats" | grep -Eq 'cpu|user'; then
  printf '%s\n' "$stats" | grep -Ei 'cpu|user|wall' | sed 's/^/  /'
else
  printf '  (no CPU line in --stats output; not fatal)\n'
fi

note "Windows-hostile member names are refused, not written (E2-S6)"
# Built with the host tar, because xc itself refuses to *pack* these names --
# which is the point: the archive has to come from somewhere else, the way a
# hostile one would.
HOSTILE="$WORK/hostile"
mkdir -p "$HOSTILE"
for name in 'NUL' 'has:colon' 'trailing.' 'trailing '; do
  printf 'pwned\n' > "$HOSTILE/$name" 2>/dev/null || true
done
if (cd "$WORK" && tar -cf hostile.tar hostile 2>/dev/null); then
  refused=0
  out="$WORK/out-hostile"
  if xcw -x hostile.tar out-hostile >/dev/null 2>&1; then
    # Refusing the whole archive is the expected answer; if a build ever
    # accepts it, none of the hostile names may have reached the destination.
    for name in 'NUL' 'has:colon' 'trailing.' 'trailing '; do
      [ -e "$out/hostile/$name" ] && fail "restored a hostile member: $name"
    done
    printf '  archive accepted, but no hostile name was written\n'
  else
    refused=1
    printf '  archive refused outright\n'
  fi
  [ ! -e "$out/hostile/NUL" ] || fail "restored a reserved device name"
  printf '  NUL, ADS, and trailing dot/space all stayed out (refused=%s)\n' "$refused"
else
  printf '  (host tar would not store the hostile names; check skipped)\n'
fi

note "summary"
for label in "${ok[@]}"; do printf '  \033[32mok\033[0m       %s\n' "$label"; done
for label in "${skipped[@]:-}"; do
  [ -n "$label" ] && printf '  \033[33mskipped\033[0m  %s\n' "$label"
done

# tar.zst is the one format the whole product is built around; anything else
# may legitimately not survive wine, but this must.
printf '%s\n' "${ok[@]}" | grep -qx 'tar.zst' || fail "tar.zst did not round-trip"
printf '\n\033[32mwin-smoke passed\033[0m (%d of 7 containers round-tripped)\n' "${#ok[@]}"
