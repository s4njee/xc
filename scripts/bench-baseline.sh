#!/usr/bin/env bash
# S15 — reproducible pack baseline for a single host.
#
# Emits one TSV row per run to $WS/results.tsv. Nothing here is xc-specific
# beyond the binary path: the same harness measures the system-tool baselines,
# so the two are never compared through different plumbing.
#
# Comparisons are like-for-like by construction (see README, "Comparing archive
# sizes against macOS tar"): system tar is given --format=ustar --no-xattrs and
# a pre-sorted file list with --no-recursion, so it stores the same members, in
# the same order, with the same metadata as xc. Without those three, a "result"
# is measuring tar's pax headers and readdir order, not the codec.
set -uo pipefail

WS=${WS:-/mnt/nvme/tmp/xc-bench}
XC=$WS/xc/target/release/xc
OUT=$WS/out
RESULTS=${RESULTS:-$WS/results.tsv}
LISTS=$WS/lists
NPROC=$(nproc)

mkdir -p "$OUT" "$LISTS"
: > "$RESULTS"
printf 'corpus\ttool\tcodec\tlevel\tthreads\trun\twall_s\tuser_s\tsys_s\tmax_rss_kb\tout_bytes\tcpu_frac\tutil_of_%s\n' "$NPROC" >> "$RESULTS"

# Sorted member list per corpus, shared by every system-tar invocation.
build_list() {
  local corpus=$1
  local list=$LISTS/$(basename "$corpus").txt
  [ -s "$list" ] || (cd "$(dirname "$corpus")" && find "$(basename "$corpus")" | sort > "$list")
  echo "$list"
}

# run_one <corpus_label> <tool> <codec> <level> <threads> <run_idx> <outfile> <cmd>
run_one() {
  local label=$1 tool=$2 codec=$3 level=$4 threads=$5 run=$6 outfile=$7 cmd=$8
  rm -f "$outfile"
  sync
  local tf; tf=$(mktemp)
  # runstat.py stands in for GNU `time -f`, which is not installed everywhere.
  python3 "$WS/runstat.py" "$cmd" 2>"$tf" >/dev/null
  local rc=$?
  if [ $rc -ne 0 ]; then
    echo "FAILED rc=$rc: $label $tool $codec-$level T$threads run$run" >&2
    rm -f "$tf"; return 1
  fi
  local wall user sys rss
  IFS=$'\t' read -r wall user sys rss < "$tf"; rm -f "$tf"
  local bytes; bytes=$(stat -c%s "$outfile" 2>/dev/null || echo 0)
  local cpu util
  cpu=$(awk -v u="$user" -v s="$sys" -v w="$wall" 'BEGIN{ if(w>0) printf "%.2f",(u+s)/w; else print "0" }')
  util=$(awk -v c="$cpu" -v n="$NPROC" 'BEGIN{ printf "%.3f", c/n }')
  printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' \
    "$label" "$tool" "$codec" "$level" "$threads" "$run" \
    "$wall" "$user" "$sys" "$rss" "$bytes" "$cpu" "$util" >> "$RESULTS"
  echo "  $label $tool $codec-$level T$threads run$run: ${wall}s cpu=${cpu}x util=${util} ${bytes}B"
}

# bench <label> <corpus_path> <codec> <level> <threads> <runs>
bench() {
  local label=$1 corpus=$2 codec=$3 level=$4 threads=$5 runs=$6
  local list; list=$(build_list "$corpus")
  local parent; parent=$(dirname "$corpus")
  local base; base=$(basename "$corpus")

  # xc treats a trailing positional as the destination only when it carries a
  # recognized archive suffix, so these must be real extensions.
  local ext; case $codec in zstd) ext=tar.zst ;; xz) ext=tar.xz ;; esac
  local xc_out=$OUT/xc-$label-$codec$level-T$threads.$ext
  local sys_out=$OUT/sys-$label-$codec$level-T$threads.$ext
  local fmt sys_cmd
  case $codec in
    zstd) fmt=tar.zst
          sys_cmd="tar -C '$parent' --format=ustar --no-xattrs --no-recursion -cf - -T '$list' | zstd -$level -T$threads -q -o '$sys_out'" ;;
    xz)   fmt=tar.xz
          sys_cmd="tar -C '$parent' --format=ustar --no-xattrs --no-recursion -cf - -T '$list' | xz -$level -T$threads -q -c > '$sys_out'" ;;
  esac
  local xc_cmd="cd '$parent' && '$XC' pack '$base' '$xc_out' -q --format $fmt --level $level --threads $threads"

  # Warm the page cache once so run-to-run variance reflects compute, not I/O.
  bash -c "$xc_cmd" >/dev/null 2>&1; rm -f "$xc_out"

  for r in $(seq 1 "$runs"); do
    run_one "$label" xc     "$codec" "$level" "$threads" "$r" "$xc_out"  "$xc_cmd"
    run_one "$label" system "$codec" "$level" "$threads" "$r" "$sys_out" "$sys_cmd"
  done
}

echo "== environment =="
{
  echo "host: $(hostname)"
  echo "kernel: $(uname -sr)"
  echo "cpu: $(lscpu | awk -F: '/Model name/{gsub(/^ +/,"",$2);print $2; exit}')"
  echo "cores: $(lscpu | awk -F: '/^Core\(s\) per socket/{gsub(/ /,"",$2);print $2}') physical / $NPROC logical"
  echo "memory: $(free -h | awk '/^Mem:/{print $2}')"
  echo "governor: $(cat /sys/devices/system/cpu/cpu0/cpufreq/scaling_governor 2>/dev/null || echo n/a)"
  echo "workspace: $WS ($(df -hT "$WS" | tail -1 | awk '{print $2, $4" free"}'))"
  echo "corpora and output on same device: yes"
  echo "xc: $("$XC" --version 2>/dev/null) @ $(git -C "$WS/xc" rev-parse --short HEAD 2>/dev/null || echo 'no git')"
  echo "tar: $(tar --version | head -1)"
  echo "zstd: $(zstd --version 2>&1 | head -1)"
  echo "xz: $(xz --version | head -1)"
} | tee "$WS/environment.txt"


# The S15 matrix. Sized so a full run is ~1h rather than a day: cheap
# configurations get 3 runs, expensive single-threaded ones get 1 and are
# marked n=1 in the write-up. Output size does not vary between runs, so a
# single run still gives the ratio reference that the E10 gate needs.
matrix() {
  local C=$WS/corpora
  # zstd 3 — cheap, full replication both shapes
  bench bulk "$C/large1gb" zstd 3  1 3
  bench bulk "$C/large1gb" zstd 3  0 3
  bench meta "$C/split"    zstd 3  1 3
  bench meta "$C/split"    zstd 3  0 3
  # zstd 11 — xc's shipped `balanced` level
  bench bulk "$C/large1gb" zstd 11 1 3
  bench bulk "$C/large1gb" zstd 11 0 3
  bench meta "$C/split"    zstd 11 1 1
  bench meta "$C/split"    zstd 11 0 3
  # xz 6 — single-threaded runs are minutes each, so n=1
  bench bulk "$C/large1gb" xz   6  1 1
  bench bulk "$C/large1gb" xz   6  0 3
  bench meta "$C/split"    xz   6  1 1
  bench meta "$C/split"    xz   6  0 3
}


# The large-and-compressible shape E10's ratio gate actually needs: few large
# files that a codec can do real work on. `bulk` (CBZ comics) is already
# compressed and `meta` is 391k small files, so neither exercises zstd's
# jobSize/overlapLog or xz's block size the way this does.
matrix_models() {
  local C=$WS/corpora
  bench models "$C/models" zstd 3  1 3
  bench models "$C/models" zstd 3  0 3
  bench models "$C/models" zstd 11 1 3
  bench models "$C/models" zstd 11 0 3
  bench models "$C/models" xz   6  1 1
  bench models "$C/models" xz   6  0 3
}
echo
echo "== runs =="
"$@"
echo
echo "results: $RESULTS"
