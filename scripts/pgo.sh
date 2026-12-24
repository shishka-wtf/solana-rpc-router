#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/.."

export RUSTFLAGS="--cfg tracing_unstable"
BUILT=target/$(rustc -vV | sed -n 's/^host: //p')/release/solana-rpc-router

cargo pgo build -- -p solana-rpc-router "$@"
ROUTER_BIN=$BUILT scripts/bench.sh load
cargo pgo optimize build -- -p solana-rpc-router "$@"
echo "$BUILT"
