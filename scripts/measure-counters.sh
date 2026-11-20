#!/usr/bin/env bash
set -euo pipefail
export LC_ALL=C

core="${CORE:-2}"
filter="${1:-}"
passes=(
    "instructions:u,cycles:u,branch-instructions:u,branch-misses:u"
    "L1-dcache-loads:u,L1-dcache-load-misses:u,cache-references:u,cache-misses:u"
    "dTLB-load-misses:u,iTLB-load-misses:u,page-faults:u"
)

count_events() {
    taskset -c "$core" perf stat -x $'\t' -e "$2" -o "$3" -- \
        "$binary" --ignored --exact "$1" --nocapture --test-threads=1
}

if ! command -v perf > /dev/null; then
    echo "perf is missing. On Debian it comes with the linux-perf package." >&2
    exit 1
fi
paranoid=$(cat /proc/sys/kernel/perf_event_paranoid)
if (( paranoid > 2 )); then
    echo "kernel.perf_event_paranoid is $paranoid, and the :u events open at 2 or lower." >&2
    echo "sudo sysctl kernel.perf_event_paranoid=2" >&2
    exit 1
fi

cd "$(dirname "$0")/.."
(cd guests && CARGO_INCREMENTAL=0 cargo build --release --offline)
build_log=$(cargo test --profile measure -p nak-host --no-run 2>&1) || { echo "$build_log" >&2; exit 1; }
binary=$(sed -n 's/.*Executable unittests src\/main.rs (\(.*\))$/\1/p' <<< "$build_log")
mapfile -t tests < <("$binary" --list --ignored \
    | sed -n 's/^\(.*::measure_[a-z0-9_]*\): test$/\1/p' | grep -F -- "$filter")
if (( ${#tests[@]} == 0 )); then
    echo "No measure test matches '$filter'." >&2
    exit 1
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

for test in "${tests[@]}"; do
    echo
    echo "== $test (pinned to cpu $core)"
    for pass in "${passes[@]}"; do
        count_events "$test" "$pass" "$work/run" > "$work/out"
        NAK_MEASURE_SAMPLES=0 count_events "$test" "$pass" "$work/floor" > /dev/null
        read -r units unit < <(sed -n 's/.*: \([0-9]*\) \([a-z]*\)s in [0-9]* runs$/\1 \2/p' "$work/out") || true
        if [[ -z "${units:-}" ]]; then
            echo "$test printed no units, so it is skipped (a test that needs NAK_DOOM_IMAGE skips without it)"
            continue 2
        fi
        if [[ "$pass" == "${passes[0]}" ]]; then
            grep -F ' ms best' "$work/out"
            printf '%-26s %16s %16s %16s %14s\n' event run floor difference "per $unit"
        fi
        awk -F'\t' -v units="$units" '
            /^#/ || NF < 3 { next }
            FNR == NR { floor[$3] = $1; next }
            {
                note = ($5 + 0 < 100) ? sprintf("  counted %s%% of the time, scaled", $5) : ""
                if ($1 ~ /^[0-9]+$/ && floor[$3] ~ /^[0-9]+$/) {
                    difference[$3] = $1 - floor[$3]
                    printf "%-26s %16.0f %16.0f %16.0f %14.4f%s\n", $3, $1, floor[$3], difference[$3], difference[$3] / units, note
                } else {
                    printf "%-26s %16s %16s%s\n", $3, $1, floor[$3], note
                }
            }
            END {
                if (difference["cycles:u"] > 0) {
                    printf "%-26s %16.2f\n", "instructions per cycle", difference["instructions:u"] / difference["cycles:u"]
                }
            }
        ' "$work/floor" "$work/run"
    done
done
