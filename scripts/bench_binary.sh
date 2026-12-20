#!/usr/bin/env bash
# Single-file size and median cold start; advisory timings only.
set -euo pipefail
export LC_ALL=C
binary=${1:-"$(dirname "$0")/../build/mnemosyne"}
runs=${RUNS:-5}
[[ -x "$binary" && "$runs" =~ ^[1-9][0-9]*$ ]] || { echo 'expected executable and positive RUNS' >&2; exit 2; }
bytes=$(wc -c < "$binary" | tr -d ' ')
mb=$(awk -v b="$bytes" 'BEGIN{printf "%.1f", b/1048576}')
printf 'binary_bytes=%s\nbinary_mb=%s\nsize_bytes=%s\nsize_mb=%s\n' "$bytes" "$mb" "$bytes" "$mb"
if (( bytes <= 104857600 )); then echo size_status=ok; else echo size_status=over_budget; fi
TIMEFORMAT='%3R'
median=$(for ((i=0;i<runs;i++)); do { time "$binary" --help >/dev/null; } 2>&1; done | sort -n | awk '{a[NR]=$1} END{print int((a[int((NR+1)/2)]+a[int((NR+2)/2)])*500000)}')
printf 'cold_start_us_median=%s\ncold_start_runs=%s\n' "$median" "$runs"
if (( median <= 300000 )); then echo cold_start_status=ok; else echo cold_start_status=over_goal; fi
