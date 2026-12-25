#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

MODE=${1:-steady}
export CONFIG_PATH=${CONFIG_PATH:-configs/pool.yaml}
export SCENARIO=${SCENARIO:-pool}
ROUTER_CPUS=${ROUTER_CPUS:-0}
BACKEND_CPUS=${BACKEND_CPUS:-12-19}
LOAD_CPUS=${LOAD_CPUS:-2-11}
BIN=${BIN:-target/release}
NODES=(9102 9112 9122)
DELAYS=(${DELAYS:-0 0 0})
AFTER=${AFTER:-3}
FREEZE=${FREEZE:-3}
LAST=$((${#NODES[@]} - 1))

case $MODE in
    steady | down | dead | frozen | sick) ;;
    *)
        echo "usage: $0 [steady|down|dead|frozen|sick]" >&2
        exit 2
        ;;
esac

ready() {
    until (exec 3<>"/dev/tcp/${1%:*}/${1#*:}") 2>/dev/null; do sleep 0.1; done
}

cargo build --release
trap 'kill -CONT $(jobs -p) 2>/dev/null; kill $(jobs -p) 2>/dev/null' EXIT
ONLY=9101,9103,9113 taskset -c "$BACKEND_CPUS" "$BIN/backends" &
for index in "${!NODES[@]}"; do
    STATUS=200
    if [ "$index" = "$LAST" ] && [ "$MODE" = down ]; then
        continue
    fi
    if [ "$index" = "$LAST" ] && [ "$MODE" = sick ]; then
        STATUS=503
    fi
    ONLY=${NODES[$index]} DELAY_MS=${DELAYS[$index]} STATUS=$STATUS taskset -c "$BACKEND_CPUS" "$BIN/backends" &
    VICTIM=$!
    ready "127.0.0.1:${NODES[$index]}"
done
ready 127.0.0.1:9113
RUST_LOG=${RUST_LOG:-warn} taskset -c "$ROUTER_CPUS" "${ROUTER_BIN:-$BIN/solana-rpc-router}" &
ROUTER=$!
ready 127.0.0.1:8899
case $MODE in
    steady | down) taskset -c "$LOAD_CPUS" "$BIN/check" ;;
    dead) (sleep "$AFTER" && kill "$VICTIM") & ;;
    frozen) (sleep "$AFTER" && kill -STOP "$VICTIM" && sleep "$FREEZE" && kill -CONT "$VICTIM") & ;;
esac
taskset -c "$LOAD_CPUS" "$BIN/load"
curl -s 127.0.0.1:8899/metrics | grep -E '^router_node_(requests|failures|timeouts|retries)_total|^router_node_(latency|rating)_seconds'
kill -TERM "$ROUTER"
wait "$ROUTER" 2>/dev/null || true
