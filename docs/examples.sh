#!/bin/sh
set -eu

# Smoke-test the five core job examples. Set XC_BIN to a built xc binary, or
# leave it as `xc` when the binary is already on PATH.
XC_BIN=${XC_BIN:-xc}
root=$(mktemp -d "${TMPDIR:-/tmp}/xc-docs.XXXXXX")
trap 'rm -rf "$root"' EXIT INT TERM

mkdir -p "$root/project"
printf 'hello\n' >"$root/project/README.txt"
printf 'port=8080\n' >"$root/project/config.yml"

(
  cd "$root"
  "$XC_BIN" pack project
  "$XC_BIN" list project.tar.zst >/dev/null
  "$XC_BIN" info --json project.tar.zst >/dev/null
  "$XC_BIN" check project.tar.zst --json >/dev/null
  rm -rf project
  "$XC_BIN" unpack project.tar.zst
  test -f project/project/README.txt
  "$XC_BIN" -x --member project/config.yml project.tar.zst selected
  test -f selected/project/config.yml
)
