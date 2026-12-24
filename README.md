# solana-rpc-router

An HTTP reverse proxy that sends each Solana JSON-RPC method to the service that serves it: Cloudbreak, Superbank or Agave.

## Why it exists

This router belongs to the change described in [RPC 2.0 and Agave RPC Removal](https://solana.com/upgrades/rpc-v2-0-and-agave-rpc-removal) (Solana Foundation, December 2026).

Agave v5.0 is planned to stop serving 31 of its 54 standard HTTP methods.
Account reads move to [Cloudbreak](https://github.com/solana-rpc/cloudbreak), which answers from PostgreSQL.
Ledger history moves to [Superbank](https://github.com/solana-rpc/superbank), which answers from ClickHouse.
Agave keeps 23 methods that need a live node, such as `sendTransaction`.
A removed method answers `-32601 Method not found`, so a client that still talks to one Agave node loses most reads.

The announcement tells operators to put a router in front of the three services and does not ship one.
This repository is that router: one endpoint for clients, three services behind it.

```text
                              +--> Cloudbreak   account state
client --> solana-rpc-router --+--> Superbank    ledger history
                              +--> Agave v5.0   live node
```

## What it does

- Reads the `method` of a call and forwards the call to the backend that serves this method.
- Forwards the request body and the response body unchanged. A response is streamed, not buffered.
- Splits a JSON-RPC batch by backend, sends the parts in parallel and merges the answers in the order of the request.
- Sends a method it does not know to the `fallback` backend.
- Compresses an answer with zstd or gzip when the client accepts it and the backend sent it plain. Reads request bodies that arrive compressed.
- Reports counters on `GET /health`.
- Optional: keeps the newest blocks from a Yellowstone gRPC stream in memory and answers `getBlock` and `getTransaction` for them without calling a backend. See [Head cache](#head-cache).

It does not terminate TLS, check API keys, limit rates, balance between several nodes of one kind or proxy WebSocket subscriptions.
Put it behind the load balancer that already does those things.

## Run

```bash
cargo build --release
```

```bash
CONFIG_PATH=configs/router.yaml target/release/solana-rpc-router
```

The code is Rust edition 2024 and was built with Rust 1.98.
Logs are JSON lines on stdout. `RUST_LOG` sets the level.

## Configuration

One YAML file. `CONFIG_PATH` names it, the default is `configs/router.yaml`.

```yaml
listen: 0.0.0.0:8899
cores: [0, 1, 2, 3]
backends:
  agave: 127.0.0.1:8898
  cloudbreak: 127.0.0.1:8080
  superbank: 127.0.0.1:8081
fallback: agave
routes:
  getSlot: superbank
```

| Key | Meaning |
|---|---|
| `listen` | Address for clients. |
| `cores` | One worker thread per listed CPU, pinned to it. |
| `workers` | Number of worker threads without pinning. Used when `cores` is absent. The default is one per CPU. |
| `backends` | `host:port` of each service. The router speaks plain HTTP/1.1 to them and keeps connections open. |
| `fallback` | Backend for a method that is not in the table, and for a body that is not a JSON-RPC call. |
| `routes` | Optional. Moves single methods to another backend. |
| `compress` | Optional. `false` stops the router from compressing answers itself. An answer that a backend compressed still passes through. |
| `head` | Optional. Turns the head cache on. See below. |

## Where each method goes

The table follows the announcement.

| Backend | Methods |
|---|---|
| Cloudbreak | `getAccountInfo`, `getMultipleAccounts`, `getBalance`, `getProgramAccounts`, `getTokenAccountsByOwner`, `getTokenAccountsByDelegate`, `getTokenAccountBalance`, `getTokenSupply`, `getGenesisHash`, `getVersion`, `getSlot`, `getHealth`, `getSupply`, `getLargestAccounts`, `getTokenLargestAccounts`, `getVoteAccounts`, `getTokenAccountsByMint` |
| Superbank | `getTransaction`, `getSignaturesForAddress`, `getSignatureStatuses`, `getBlock`, `getBlocks`, `getBlocksWithLimit`, `getBlockHeight`, `getBlockTime`, `getTransactionCount`, `getLatestBlockhash`, `isBlockhashValid`, `getFirstAvailableBlock`, `minimumLedgerSlot`, `getInflationReward`, `getEpochSchedule`, `getTransactionsForAddress` |
| Agave | `sendTransaction`, `simulateTransaction`, `requestAirdrop`, `getFeeForMessage`, `getRecentPrioritizationFees`, `getClusterNodes`, `getLeaderSchedule`, `getSlotLeader`, `getSlotLeaders`, `getIdentity`, `getEpochInfo`, `getInflationGovernor`, `getInflationRate`, `getBlockCommitment`, `getBlockProduction`, `getRecentPerformanceSamples`, `getHighestSnapshotSlot`, `getMaxRetransmitSlot`, `getMaxShredInsertSlot`, `getMinimumBalanceForRentExemption`, `getStakeMinimumDelegation`, `getAgGenesisCert`, `getVatActiveSetRankMap` |

Notes:

- `getSlot` and `getHealth` are served by both Cloudbreak and Superbank. They go to Cloudbreak here. `routes` can move them.
- `getSupply`, `getLargestAccounts`, `getTokenLargestAccounts` and `getVoteAccounts` need Cloudbreak's optional modules.
- `getTokenAccountsByMint` and `getTransactionsForAddress` are new methods of Cloudbreak and Superbank. Agave never had them.
- With `fallback: agave` an unknown method gets Agave's own `-32601`.

The lists live in [methods.rs](services/router/src/app/methods.rs).

## Behaviour a client can rely on

- A single call reaches its backend with the same body bytes the client sent. A body that arrives with `Content-Encoding: gzip` or `zstd` is decompressed first and forwarded plain.
- Hop-by-hop headers are removed in both directions. Every other header passes through, `Accept-Encoding` included.
- An answer that a backend compressed is passed on as it is. An answer that comes back plain is compressed by the router when the client accepts `zstd` or `gzip` and the answer is 1 KiB or larger. `zstd` wins when the client accepts both. Such an answer has `Content-Encoding`, `Vary: accept-encoding` and no `Content-Length`.
- A batch whose calls all belong to one backend is forwarded as it is. A mixed batch is split and merged. A notification inside a batch gets no answer, as JSON-RPC requires.
- The parts of a split batch are sent without `Accept-Encoding`, because the router has to read the answers to merge them. The merged answer carries `Content-Type` and no other header of the backends. If one part fails, the whole batch fails.
- The router retries a call only when it can prove that the backend never received it: the call was not written to a reused connection that the backend had already closed.
- The router never changes a JSON-RPC error. A backend error passes through with its status and body.
- A client that closes its connection, or only the sending half of it, cancels its request: the router drops the connection to the backend.
- A client connection that sends nothing for 60 seconds is closed.
- On `SIGTERM` or `SIGINT` the router stops accepting connections, gives requests in flight up to 10 seconds to finish and exits.

HTTP errors that the router produces itself:

| Status | When |
|---|---|
| 400 | The request body could not be read or decompressed. |
| 405 | Not a `POST`, and not `GET /health`. |
| 408 | The client did not finish the body in 30 seconds. |
| 413 | The body is larger than 1 MiB, as sent or after decompression. |
| 415 | The body has a `Content-Encoding` other than `gzip` or `zstd`. |
| 502 | The backend could not be reached in 3 seconds, closed the connection, or answered a part of a split batch with something that is not a matching batch. |
| 504 | The backend did not start to answer in 60 seconds. |

`GET /health` answers `200` with counters per backend. It tells that the router runs. It does not tell how far a backend is behind the cluster.

```json
{"workers":4,"head":{"hits":0,"slot":0,"finalized":0,"bytes":0,"memo":0},"agave":{"requests":10,"failures":0,"timeouts":0},"cloudbreak":{"requests":52,"failures":0,"timeouts":0},"superbank":{"requests":31,"failures":0,"timeouts":0}}
```

## Head cache

Most `getBlock` and `getTransaction` traffic asks for blocks that are a few seconds old.
With the head cache the router subscribes to a Yellowstone gRPC (Geyser) stream of an Agave node, keeps the newest `slots` confirmed blocks in memory and answers those two methods itself.
A request for anything older goes to the backend as before.

Build with the feature and add a `head` section to the config:

```bash
cargo build --release --features solana-rpc-router/head
```

```yaml
head:
  geyser: http://127.0.0.1:10000
  slots: 1000
  threads: 2
  memo_megabytes: 1024
```

| Key | Meaning |
|---|---|
| `geyser` | Yellowstone gRPC endpoint. An `x-token` comes from the environment variable `GEYSER_X_TOKEN`. |
| `slots` | How many newest slots to keep. |
| `threads` | Threads that turn stored blocks into JSON. They are separate from the workers. |
| `memo_megabytes` | Limit for finished `getBlock` answers kept for reuse. |

The rule of the cache: it answers only when the answer is certain, and it never produces an error.
In every other case the request goes to the backend, as if there were no cache:

- the slot or the signature is not in memory;
- the request asks for `finalized` (the default) and the slot is not finalized yet;
- the request asks for `processed`;
- the options contain a key the cache does not know, for example Superbank's `footer`;
- the encoder refuses the request, for example a version 1 transaction with `maxSupportedTransactionVersion: 0`;
- all encoder threads are busy, or the same block is being encoded right now;
- the call is inside a batch.

The JSON comes from Agave's own encoder (`solana-transaction-status` 4.4.1), so the answer has the shape an Agave node returns.
`scripts/compare.py` checks this against any reference RPC endpoint. See [docs/benchmarks.md](docs/benchmarks.md) for the result on mainnet.

What it costs:

- Memory: about 1.8 MB per slot on mainnet in December 2026, plus `memo_megabytes`.
- One CPU core spends about 11% on the stream.
- A `getTransaction` answer costs 160 to 440 µs of CPU on an encoder thread on average. Transactions with long instruction data cost the most.
- A `getBlock` answer is encoded once per block, set of options and compression, then served from memory. The first request for it starts the encoding and goes to the backend.

A stored `getBlock` answer is kept compressed for clients that ask for `zstd` or `gzip`. Serving it costs no compression work per request, see [docs/design.md](docs/design.md#compression).

Limits to know:

- The cache checks the method, the parameters and the id of a call. It does not check the rest of the JSON-RPC envelope, so a malformed call that a backend would reject can still get an answer.
- After a reconnect the stream continues from the current slot. Slots missed in between are not in memory and go to the backend.
- Without the `head` feature a config with a `head` section stops the router at start.

## Performance

One worker thread on one CPU core forwards about 84,000 requests per second on loopback, and about 3 GiB/s when responses are 1 MiB each.
The router's own code takes about 2.3% of the CPU time of a request. The rest is the kernel TCP stack and the HTTP library.

Compression is the one expensive thing a worker can be asked to do: an 8 KiB answer costs about 29 µs of CPU with zstd and 40 µs with gzip, against 13 µs for passing it on plain.
If the load balancer in front already compresses, set `compress: false`.

- [docs/design.md](docs/design.md): the options that were compared and why each choice was made.
- [docs/benchmarks.md](docs/benchmarks.md): numbers, the flamegraph and how to repeat the measurements.

## Layout

```text
services/router   the router
services/bench    mock backends, load generator, behaviour check, micro benchmark, naive baseline
packages/logger   JSON logging
scripts           bench.sh, pgo.sh, compare.py, breakdown.py
configs           example configs
docs              design and benchmarks
```

## License

Apache License 2.0, see [LICENSE](LICENSE).
