#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

MODE=${1:-load}
export CONFIG_PATH=${CONFIG_PATH:-configs/bench.yaml}
ROUTER=${ROUTER:-solana-rpc-router}
ROUTER_CPUS=${ROUTER_CPUS:-0}
BACKEND_CPUS=${BACKEND_CPUS:-12-19}
LOAD_CPUS=${LOAD_CPUS:-2-11}
EVENTS=${EVENTS:-cycles instructions L1-dcache-load-misses cache-misses branch-misses}
OUTPUT=${OUTPUT:-docs/flamegraph.svg}
PROFILE=release
WORK=$(mktemp -d)
WRAP=()

case $MODE in
    load) ;;
    counters)
        WRAP=(perf stat -x, -o "$WORK/stat" -e "$(printf '%s:u,%s:k,' $(for event in $EVENTS; do echo "$event" "$event"; done) | sed 's/,$//')" --)
        ;;
    flamegraph)
        PROFILE=profiling
        export RUSTFLAGS="--cfg tracing_unstable -C force-frame-pointers=yes"
        export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-target/frames}
        export SCENARIO=${SCENARIO:-mix}
        WRAP=(perf record -q -e "${EVENT:-cycles}" -F 2999 -g -o "$WORK/perf.data" --)
        ;;
    *)
        echo "usage: $0 [load|counters|flamegraph]" >&2
        exit 2
        ;;
esac
BIN=${BIN:-${CARGO_TARGET_DIR:-target}/$PROFILE}

ready() {
    until (exec 3<>"/dev/tcp/${1%:*}/${1#*:}") 2>/dev/null; do sleep 0.1; done
}

cargo build --profile "$PROFILE" ${HEAD:+--features solana-rpc-router/head}
trap 'kill $(jobs -p) 2>/dev/null; rm -rf "$WORK"' EXIT
taskset -c "$BACKEND_CPUS" "$BIN/backends" &
ready 127.0.0.1:9103
RUST_LOG=${RUST_LOG:-warn} taskset -c "$ROUTER_CPUS" "${WRAP[@]}" "${ROUTER_BIN:-$BIN/$ROUTER}" &
WRAPPED=$!
ready 127.0.0.1:8899
if [ "$ROUTER" != baseline ] && [ -z "${TARGET:-}" ]; then
    taskset -c "$LOAD_CPUS" "$BIN/check"
fi
if [ -n "${HEAD:-}" ]; then
    sleep 5
fi
taskset -c "$LOAD_CPUS" "$BIN/load" | tee "$WORK/load"
kill -TERM "$(pgrep -P "$WRAPPED" -x "${ROUTER:0:15}" || echo "$WRAPPED")"
wait "$WRAPPED" 2>/dev/null || true

case $MODE in
    counters)
        REQUESTS=$(sed -n 's/.*total=//p' "$WORK/load" | paste -sd+ | bc)
        awk -F, -v requests="$REQUESTS" '
            $1 ~ /^[0-9]+$/ {
                parts = split($3, part, /[\/:]/)
                count[part[parts - 1], part[parts]] += $1
                seen[part[parts - 1]] = 1
            }
            END {
                printf "%-24s %12s %12s\n", "per request", "user", "kernel"
                for (event in seen) printf "%-24s %12.1f %12.1f\n", event, count[event, "u"] / requests, count[event, "k"] / requests
            }' "$WORK/stat" | sort
        ;;
    flamegraph)
        STACKS=${STACKS:-$WORK/stacks}
        perf script -i "$WORK/perf.data" 2>/dev/null | inferno-collapse-perf > "$STACKS"
        inferno-flamegraph --title "$ROUTER, scenario $SCENARIO, ${EVENT:-cycles}" < "$STACKS" > "$OUTPUT"
        python3 scripts/breakdown.py "$STACKS"
        ;;
esac
