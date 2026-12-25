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
- Takes any number of nodes for each backend. A request goes to the node with the best latency rating, and a node that fails is left alone for 10 seconds. See [Several nodes of one kind](#several-nodes-of-one-kind).
- Compresses an answer with zstd or gzip when the client accepts it and the backend sent it plain. Reads request bodies that arrive compressed.
- Reports counters on `GET /health` and Prometheus metrics on `GET /metrics`. See [Metrics](#metrics).
- Optional: keeps the newest blocks from a Yellowstone gRPC stream in memory and answers `getBlock` and `getTransaction` for them without calling a backend. See [Head cache](#head-cache).

It does not terminate TLS, check API keys, limit rates or proxy WebSocket subscriptions.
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

The same in a container:

```bash
docker build -t solana-rpc-router .
```

```bash
docker run --network host -v "$PWD/configs/router.yaml:/etc/solana-rpc-router/config.yaml:ro" solana-rpc-router
```

The image holds the binary and no config. `CONFIG_PATH` in the image is `/etc/solana-rpc-router/config.yaml`, so mount a config there.
With `--network host` the router has the `127.0.0.1` of the host, where the example config expects the backends.
The process runs as a user without root rights, so the config file must be readable by everyone.

## Configuration

One YAML file. `CONFIG_PATH` names it, the default is `configs/router.yaml`.

```yaml
listen: 0.0.0.0:8899
cores: [0, 1, 2, 3]
backends:
  agave: 127.0.0.1:8898
  cloudbreak:
    - 10.0.0.11:8080
    - 10.0.0.12:8080
  superbank:
    - 10.0.0.21:8081
    - 10.0.0.22:8081
    - 10.0.1.21:8081
fallback: agave
routes:
  getSlot: superbank
```

| Key | Meaning |
|---|---|
| `listen` | Address for clients. |
| `cores` | One worker thread per listed CPU, pinned to it. |
| `workers` | Number of worker threads without pinning. Used when `cores` is absent. The default is one per CPU. |
| `backends` | `host:port` of each service: one address, or a list of any length. The router speaks plain HTTP/1.1 to them and keeps connections open. |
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

## Several nodes of one kind

A backend is one address or a list of addresses. With a list the router picks a node for every request. Each worker thread picks on its own:

- For each node the worker keeps a latency estimate: the time from sending a request to the start of the answer, averaged over about the last second.
- The rating of a node is `latency estimate × (requests in flight + 1)`. The requests in flight are the ones this worker has on that node. The request goes to the node with the lowest rating.
- A node without an estimate gets the next request as a trial, one trial at a time. This is how a new node gets measured, and a node that got no request for 10 seconds.
- A node fails when no connection can be opened, when the connection breaks, when the answer does not start in 60 seconds, or when the answer has status 5xx or 429. A node that failed rests for 10 seconds and then gets one trial.
- A call that a node provably never received goes to another node, 3 attempts at most.

What follows:

- Nodes that are equally fast share the load. A slower node gets less. A node in another region gets trials only, as long as the near nodes keep up.
- A node that is down costs clients nothing while another node is up: a trial that cannot connect goes to another node.
- When a node dies under load, the requests that are in flight on it get a `502`, and no request after them does. In the [test](docs/benchmarks.md#when-a-node-fails) that was 21 of 543,038 requests.
- A node that answers `5xx` or `429` gets one request per worker every 10 seconds, and the client of that request gets that answer.
- A node that stops answering holds the requests that are in flight on it, about as many as a healthy node has in flight at that moment. They wait until the node answers, 60 seconds at most.
- With one address per backend nothing changes: there is no choice and no other node to try.

What the router does not do:

- It does not test nodes on its own. It learns from the requests of clients, so every trial is a request of a client. A node that accepts connections and never answers costs one request per worker a `504` after 60 seconds, about once in 70 seconds, until it is taken out of the config.
- It does not know how far a node is behind the cluster. The nodes of one kind must serve the same data. A node that fell behind still answers fast and still gets requests.
- It does not repeat a call that was sent, also not a read that would be safe to repeat.
- It does not reload the config. A new node needs a restart.
- Workers do not share their estimates.

[docs/design.md](docs/design.md#several-nodes-choosing-by-latency) compares this rule with round robin, least requests in flight and three other rules.

## Behaviour a client can rely on

- A single call reaches its backend with the same body bytes the client sent. A body that arrives with `Content-Encoding: gzip` or `zstd` is decompressed first and forwarded plain.
- Hop-by-hop headers are removed in both directions. Every other header passes through, `Accept-Encoding` included.
- An answer that a backend compressed is passed on as it is. An answer that comes back plain is compressed by the router when the client accepts `zstd` or `gzip` and the answer is 1 KiB or larger. `zstd` wins when the client accepts both. Such an answer has `Content-Encoding`, `Vary: accept-encoding` and no `Content-Length`.
- A batch whose calls all belong to one backend is forwarded as it is. A mixed batch is split and merged. A notification inside a batch gets no answer, as JSON-RPC requires.
- The parts of a split batch are sent without `Accept-Encoding`, because the router has to read the answers to merge them. The merged answer carries `Content-Type` and no other header of the backends. If one part fails, the whole batch fails.
- The router sends a call a second time only when it can prove that the node never received it: no connection could be opened, or the call was not written to a reused connection that the node had already closed. With several nodes of one kind the call then goes to another node. A call that was written to a connection is never repeated.
- The router never changes a JSON-RPC error. A backend error passes through with its status and body.
- A client that closes its connection, or only the sending half of it, cancels its request: the router drops the connection to the backend.
- A client connection that sends nothing for 60 seconds is closed.
- On `SIGTERM` or `SIGINT` the router stops accepting connections, gives requests in flight up to 10 seconds to finish and exits.

HTTP errors that the router produces itself:

| Status | When |
|---|---|
| 400 | The request body could not be read or decompressed. |
| 405 | Not a `POST`, and not `GET /health` or `GET /metrics`. |
| 408 | The client did not finish the body in 30 seconds. |
| 413 | The body is larger than 1 MiB, as sent or after decompression. |
| 415 | The body has a `Content-Encoding` other than `gzip` or `zstd`. |
| 502 | The node could not be reached in 3 seconds and neither could the nodes tried after it, the node closed the connection, or it answered a part of a split batch with something that is not a matching batch. |
| 504 | The node did not start to answer in 60 seconds. |

`GET /health` answers `200` with counters per node. It tells that the router runs. It does not tell how far a node is behind the cluster.
`latency_us` is the latency estimate in microseconds, 0 when no worker has one. `resting` is the number of workers that leave the node alone at this moment.

```json
{"workers":4,"head":{"hits":0,"slot":0,"finalized":0,"bytes":0,"memo":0},"agave":[{"address":"127.0.0.1:8898","requests":10,"failures":0,"timeouts":0,"latency_us":412,"resting":0}],"cloudbreak":[{"address":"10.0.0.11:8080","requests":31,"failures":0,"timeouts":0,"latency_us":655,"resting":0},{"address":"10.0.0.12:8080","requests":21,"failures":1,"timeouts":0,"latency_us":0,"resting":1}],"superbank":[{"address":"10.0.0.21:8081","requests":31,"failures":0,"timeouts":0,"latency_us":2140,"resting":0}]}
```

## Metrics

`GET /metrics` answers in the Prometheus text format, compressed when the scraper accepts it.

| Metric | Labels | Meaning |
|---|---|---|
| `router_request_seconds` | `method` | Histogram: time from the request head to the response head. `method` is a method from the table above, `other` or `batch`. Its `_count` is the request rate. |
| `router_rejected_total` | `status` | Requests the router answered with an error status of its own. |
| `router_request_bytes_total`, `router_response_bytes_total` | | Body bytes received from clients and sent to them. |
| `router_compressed_total` | `coding` | Answers the router compressed itself. |
| `router_inflight_requests`, `router_client_connections` | `worker` | Requests being served and open client connections. |
| `router_accept_errors_total` | `worker` | Client connections a worker failed to accept. |
| `router_node_requests_total`, `router_node_failures_total`, `router_node_timeouts_total` | `backend`, `node` | Requests sent to a node, and how many of them failed or got no answer in time. |
| `router_node_retries_total` | `backend`, `node` | Calls the node never received and another node got. |
| `router_node_connects_total` | `backend`, `node` | Connections opened to the node. |
| `router_node_seconds` | `backend`, `node` | Histogram: time from sending a request to a node until its response head. |
| `router_node_latency_seconds` | `backend`, `node` | The latency estimate of the node. |
| `router_node_rating_seconds` | `backend`, `node` | The rating the workers choose by. Lower is better. |
| `router_node_pending`, `router_node_resting` | `backend`, `node` | Requests in flight on the node, and workers that leave it alone after a failure. |
| `router_thread_cpu_seconds_total`, `router_thread_runqueue_seconds_total` | `thread` | Time a thread ran on a CPU, and time it was ready to run and had to wait for one. Worker threads are `router-0`, `router-1` and so on. |
| `process_resident_memory_bytes`, `process_open_fds`, `process_max_fds` | | Memory and file descriptors of the process. |
| `router_head_*` | | Head cache: hits by method, newest and finalized slot, stored bytes, the memo and its limit, busy encoder threads, requests the encoders refused, starts of the block stream. |

The buckets of the histograms are powers of two, from 1 µs to 67 s.
A latency estimate and a rating are the mean over the workers that have one. The counters are sums over the workers.

Three questions and where to look:

- Is the router the bottleneck? The rate of `router_thread_cpu_seconds_total` of a worker thread is the share of a core it uses, and 1 is the limit. A growing `router_thread_runqueue_seconds_total` means the thread waits for its core because something else runs there.
- Which node is slow or failing? `router_node_seconds` and `router_node_failures_total` per node, and `router_node_rating_seconds` shows what the workers made of it.
- What do clients see? `router_request_seconds` per method, and `router_rejected_total` for errors the router produced.

The router does not read answers, so a JSON-RPC error inside a `200` answer is not counted.
`/metrics` and `/health` are served on the port for clients and name the addresses of the nodes. Close both paths on the load balancer in front.
[docs/design.md](docs/design.md#metrics) maps the metrics to the USE method and to rate, errors and duration.

## Head cache

Most `getBlock` and `getTransaction` traffic asks for blocks that are a few seconds old.
With the head cache the router subscribes to a Yellowstone gRPC (Geyser) stream of an Agave node, keeps the newest `slots` confirmed blocks in memory and answers those two methods itself.
A request for anything older goes to the backend as before.

Build with the feature and add a `head` section to the config:

```bash
cargo build --release --features solana-rpc-router/head
```

For the image the same feature goes into a build argument:

```bash
docker build --build-arg FEATURES=solana-rpc-router/head -t solana-rpc-router .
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

One worker thread on one CPU core forwards about 83,000 requests per second on loopback, and about 3 GiB/s when responses are 1 MiB each.
The router's own code takes about 3.6% of the CPU time of a request. The rest is the kernel TCP stack and the HTTP library.

Compression is the one expensive thing a worker can be asked to do: an 8 KiB answer costs about 29 µs of CPU with zstd and 40 µs with gzip, against 13 µs for passing it on plain.
If the load balancer in front already compresses, set `compress: false`.

- [docs/design.md](docs/design.md): the options that were compared and why each choice was made.
- [docs/benchmarks.md](docs/benchmarks.md): numbers, the flamegraph and how to repeat the measurements.

## Layout

```text
services/router   the router
services/bench    mock backends, load generator, behaviour check, micro benchmark, naive baseline
packages/logger   JSON logging
scripts           bench.sh, pool.sh, pgo.sh, compare.py, breakdown.py
configs           example configs
docs              design and benchmarks
```

## License

Apache License 2.0, see [LICENSE](LICENSE).
