#!/bin/sh
set -eu

if [ "$#" -ne 1 ]; then
    printf 'Usage: %s archive.tar.gz\n' "$0" >&2
    exit 2
fi
root=$(CDPATH='' cd -- "$(dirname -- "$0")/.." && pwd)
archive_dir=$(CDPATH='' cd -- "$(dirname -- "$1")" && pwd)
archive_name=$(basename -- "$1")
case "$archive_name" in
    xc-*-x86_64-unknown-linux-gnu.tar.gz) ;;
    *) printf 'Not an xc Linux package name: %s\n' "$archive_name" >&2; exit 2 ;;
esac
(cd -- "$archive_dir" && sha256sum -c "$archive_name.sha256")

work=$(mktemp -d)
trap 'rm -r -- "$work"' EXIT
trap 'exit 1' HUP INT TERM
cd -- "$work"
tar -xzf "$archive_dir/$archive_name" --no-same-owner
bundle=${archive_name%.tar.gz}
prefix="$work/prefix"
mkdir -- "$prefix"
cp -R -- "$bundle/bin" "$bundle/share" "$prefix/"
version=${bundle#xc-}
version=${version%-x86_64-unknown-linux-gnu}
export LC_ALL=C.UTF-8
unset TAR_OPTIONS TAPE

xc() {
    PATH="$prefix/bin" "$prefix/bin/xc" "$@"
}
xct() {
    PATH="$prefix/bin" "$prefix/bin/xct" "$@"
}
test "$(xc --version)" = "xc $version"
test "$(xct --version)" = "xct $version"
xc --help > xc-help.txt
xct --help > xct-help.txt
grep -q 'compression progress' xc-help.txt
grep -q 'GNU tar compatibility preview' xct-help.txt
grep -q -- '--restrict' xct-help.txt
grep -q -- '--absolute-names' xct-help.txt
grep -q -- '--selinux' xct-help.txt
xct --show-snapshot-field-ranges > snapshot-ranges.txt
grep -q 'timestamp_nsec' snapshot-ranges.txt
for binary in xc xct; do
    groff -man -ww -Tutf8 "$prefix/share/man/man1/$binary.1" > "$binary.txt" 2> groff.err
    if [ -s groff.err ]; then
        cat groff.err >&2
        exit 1
    fi
    test -s "$binary.txt"
done
test -s "$prefix/share/doc/xc/BUILD-INFO"
test -s "$prefix/share/doc/xc/docs/archive-engine.md"
test -s "$prefix/share/doc/xc/docs/atime-preserve.md"
test -s "$prefix/share/doc/xc/docs/formats.md"
test -s "$prefix/share/doc/xc/docs/interoperability.md"
test -s "$prefix/share/doc/xc/docs/linux-tape.md"
test -s "$prefix/share/doc/xc/docs/name-quoting.md"
test -s "$prefix/share/doc/xc/docs/remote-archives.md"
test -s "$prefix/share/doc/xc/docs/same-order.md"
test -s "$prefix/share/doc/xc/docs/selinux.md"
test -s "$prefix/share/doc/xc/docs/source-read-failures.md"
test -s "$prefix/share/doc/xc/docs/tape-selectors.md"
test -s "$prefix/share/doc/xc/docs/xct-options.tsv"
test -s "$prefix/share/doc/xc/docs/streaming-baseline.tsv"
test -s "$prefix/share/doc/xc/docs/streaming-large-baseline.tsv"
test -s "$prefix/share/doc/xc/bench/xc_progress.py"
test -s "$prefix/share/doc/xc/bench/streaming.py"
test -s "$prefix/share/doc/xc/tests/fixtures/README.md"

printf 'package smoke payload\n' > 'payload.txt'
printf 'payload.txt\n' > expected-members
for suffix in tar tar.gz tar.bz2 tar.xz tar.zst zip 7z; do
    xc --progress=never create "xc.$suffix" payload.txt
    xc list "xc.$suffix" > members
    cmp expected-members members
    xc extract "xc.$suffix" -C "out-$suffix"
    cmp payload.txt "out-$suffix/payload.txt"
done
for suffix in gz bz2 xz zst; do
    xc --progress=never compress payload.txt "raw.$suffix"
    xc --progress=never decompress "raw.$suffix" "decoded.$suffix"
    cmp payload.txt "decoded.$suffix"
done

printf 'not kept\n' > omitted.txt
xct cvf original.tar payload.txt omitted.txt > listing
printf 'payload.txt\nomitted.txt\n' > ordered-names
xct -stf original.tar -T - < ordered-names > members
cmp ordered-names members
xct --delete -f - omitted.txt < original.tar > final.tar
xct -tf final.tar > members
cmp expected-members members
xct -xOf final.tar > xct-payload
cmp payload.txt xct-payload
printf '%s\n' "$work/payload.txt" > absolute-member
xct -cPf absolute.tar "$work/payload.txt"
xct -tPf absolute.tar > members
cmp absolute-member members
xct --absolute-names -xOf absolute.tar > xct-absolute-payload
cmp payload.txt xct-absolute-payload
xct --selinux --no-selinux -cf selinux-option.tar payload.txt
xct --selinux -xOf selinux-option.tar > selinux-payload
cmp payload.txt selinux-payload
xct -czf - --atime-preserve=system payload.txt > xct.tar.gz
xc list xct.tar.gz > members
cmp expected-members members
xct -cf - --ignore-failed-read --warning=no-failed-read absent payload.txt > recovered.tar
xct -tf recovered.tar > members
cmp expected-members members

dd if=/dev/zero of=volume-payload bs=1900 count=1 2>/dev/null
xct --restrict -c -b3 -L1536c -f part-1 -f part-2 -f part-3 volume-payload
printf '?\n!\nn part-2\nn part-3\n' |
    SHELL=/nonexistent xct --restrict -xOM -b3 -f part-1 > volume-extracted 2> volume-menu
cmp volume-payload volume-extracted
grep -q 'Invalid input. Type ? for help.' volume-menu
if grep -q 'Spawn a subshell' volume-menu; then
    exit 1
fi

for rmt_server in /usr/libexec/rmt /usr/lib/tar/rmt /usr/sbin/rmt-tar /etc/rmt; do
    if [ -x "$rmt_server" ]; then
        printf '#!/bin/sh\nshift\nexec "$@"\n' > remote-transport
        chmod 700 remote-transport
        xct --rsh-command=./remote-transport --rmt-command="$rmt_server" \
            -czf localhost:remote.tar.gz payload.txt
        xct --rsh-command=./remote-transport --rmt-command="$rmt_server" \
            -xOf localhost:remote.tar.gz > remote-decoded
        cmp payload.txt remote-decoded
        "$prefix/bin/xct" --rsh-command=./remote-transport --rmt-command="$rmt_server" \
            -I 'gzip -1' -cf localhost:remote-external.tar.gz payload.txt
        "$prefix/bin/xct" --rsh-command=./remote-transport --rmt-command="$rmt_server" \
            -I gzip -xOf localhost:remote-external.tar.gz > remote-external-decoded
        cmp payload.txt remote-external-decoded
        xct --rsh-command=./remote-transport --rmt-command="$rmt_server" \
            -cWvf localhost:remote-verified.tar payload.txt > remote-verification
        grep -Fxq 'Verify payload.txt' remote-verification
        xct --rsh-command=./remote-transport --rmt-command="$rmt_server" \
            -rf localhost:remote-verified.tar omitted.txt
        xct --rsh-command=./remote-transport --rmt-command="$rmt_server" \
            --delete -f localhost:remote-verified.tar payload.txt
        test "$(xct --rsh-command=./remote-transport --rmt-command="$rmt_server" \
            -tf localhost:remote-verified.tar)" = omitted.txt
        xct --rsh-command=./remote-transport --rmt-command="$rmt_server" \
            -c -b3 -L1536c -f localhost:remote-1 -f remote-2 -f localhost:remote-3 volume-payload
        xct --rsh-command=./remote-transport --rmt-command="$rmt_server" \
            -xOM -b3 -f localhost:remote-1 -f remote-2 -f localhost:remote-3 > remote-volumes
        cmp volume-payload remote-volumes
        break
    fi
done

xc list "$root/crates/xc-cli/tests/fixtures/rar4.rar" > members
grep -Fxq test.txt members
xc list "$root/crates/xc-cli/tests/fixtures/rar5.rar" > members
grep -Fxq test.bin members
xc extract "$root/crates/xc-cli/tests/fixtures/rar5.rar" -C out-rar5
test -s out-rar5/test.bin
if command -v rar >/dev/null 2>&1; then
    "$prefix/bin/xc" --progress=never create xc.rar payload.txt
    xc extract xc.rar -C out-rar
    cmp payload.txt out-rar/payload.txt
else
    printf 'SKIP: optional RARLAB rar writer is not installed.\n'
fi

printf 'Installed xc and xct %s and verified help, manuals, and archive operations.\n' "$version"
