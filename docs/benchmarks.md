# Benchmarks

What was measured, on what, and how to measure it again.
The reasons behind the design are in [design.md](design.md).

All numbers come from one laptop and one loopback interface.
Compare them with each other. Do not read them as what a server in a data centre will do.

[Proxying](#proxying), [Several nodes and metrics](#several-nodes-and-metrics), the micro benchmarks, the profiles and the flamegraph of `mix` were measured on this revision.
The table of build variants, the load tables of [Compression](#compression), the whole [Head cache](#head-cache) section with its flamegraph, and the comparisons in design.md that needed variant builds were measured one revision earlier, before node lists and metrics, and were not repeated. Since then that code got counters only, and every request runs about 3.6% more instructions in user space, see [What they cost](#what-they-cost).

## Setup

| | |
|---|---|
| CPU | Intel Core i7-13700H: 6 performance cores with 2 threads each (CPUs 0–11), 8 efficiency cores (CPUs 12–19) |
| Caches | 48 KiB L1 data and 1.25 MiB L2 per performance core, 24 MiB L3 shared |
| System | Linux 7.0, glibc allocator |
| Toolchain | Rust 1.98.1, release profile of this repository: `opt-level = 3`, `lto = "fat"`, `codegen-units = 1` |
| Network | loopback, HTTP/1.1 keep-alive, 64 connections |

Who runs where:

| Process | CPUs | Why |
|---|---|---|
| Router, one worker | 0 | One performance core. Its second thread, CPU 1, stays idle. |
| Mock backends | 12–19 | The efficiency cores, away from the router. |
| Load generator | 2–11 | The other performance cores. |

The parts live in [`services/bench`](../services/bench):

- `backends` starts a mock service on every backend address of the config. Each one answers a call with a JSON-RPC result of about 350 bytes that names the backend and the method. A `getMultipleAccounts` with id 2 gets an 8 KiB result, a `getBlock` with id 1 gets a 1 MiB result. The filler of these results is generated so that it compresses about as well as real answers do, see [Compression](#compression). A mock compresses nothing itself, with one exception: when `Accept-Encoding` starts with `deflate`, it answers with `deflate`. The check uses this to see that the router passes a compressed answer on untouched. Environment variables turn a mock into a slow, a small or a sick node: `DELAY_MS` waits before every answer, `HEAVY_MS` waits longer before a `getProgramAccounts` answer, `LIMIT` is the number of requests served at a time, `STATUS` is the HTTP status of every answer, and `ONLY` is the list of ports this process serves, so that one node can be a process of its own.
- `check` sends 91 cases through the router and compares every answer. It runs before every load run, and a run with a failed case stops. The cases:
  - 56 for routing: every method of the three lists reaches its backend, and an unknown method reaches the fallback;
  - 7 for odd bodies: a second `method` key inside `params`, nested objects, a body that is not JSON, a missing `method`, a `method` that is not a string, cut-off JSON, a `getBlock` with a 1 MiB answer;
  - 5 for batches: one backend; three backends with a notification and a non-object inside; an empty batch; two batches that hold only notifications;
  - 5 for HTTP: `GET` gets 405, `GET /health`, a chunked body, two pipelined requests, a `Content-Length` over the limit gets 413;
  - 11 for compression: a 1 MiB answer comes back as gzip for `br, gzip`, and as zstd for `gzip;q=0, zstd` and for `gzip, zstd;q=0.5`, each decoded and compared with the plain answer; for `deflate, gzip` the answer that the mock compressed arrives untouched; a small answer stays plain; a gzip and a zstd request body are routed; a `br` request body gets 415; a body that unfolds over the limit gets 413; a broken body gets 400; a gzip batch for three backends comes back merged as zstd;
  - 4 for metrics: `GET /metrics` is Prometheus text in which every sample has a type; the buckets of a histogram only grow and the last one equals the count; the rejections of the cases above are counted under their status; the counters of bytes, threads, connections and the process are there;
  - one for every node of the config, 3 with `configs/bench.yaml`: the node got requests, a node that is up has no failure, and a node that is down has one.
- `load` opens 64 keep-alive connections. Each connection sends the next request when the answer to the previous one has arrived. One second of warm-up, then ten seconds of measurement. With `ENCODING=gzip` or `ENCODING=zstd` every request carries that `Accept-Encoding`. The load generator does not decompress, and its MiB/s column counts bytes on the wire. Of its last two columns, `cached` is the number of answers the head cache gave in the ten seconds, `total` is every request sent, warm-up included, and `max` is the slowest request.
- `baseline` is the naive router to compare with: the default multi-thread tokio runtime, the pooled client of `hyper-util`, a full `serde_json::Value` parse of every body, a `HashMap<String, Backend>` and a response that is collected before it is sent. It reads the same config, so it also runs one thread.
- `benches/micro.rs` times the scanner, the route table, the choice of a node, the signature index and the compression levels alone.

Scenarios of `load`:

| Scenario | Requests |
|---|---|
| `single` | One `getAccountInfo` call, again and again. One backend. |
| `mix` | Ten different methods in turn: five for Cloudbreak, three for Superbank, two for Agave. |
| `medium` | `getMultipleAccounts` with an 8 KiB answer. |
| `large` | `getBlock` with a 1 MiB answer. |
| `batch` | One batch of eight calls for all three backends. The router splits it into three and merges the answers. |
| `block` | Head cache: `getBlock` for eight recent slots, full JSON. |
| `transaction` | Head cache: `getTransaction` for about 500 signatures from those slots. |
| `pool` | 99 `getAccountInfo` calls and one `getProgramAccounts` call, all for Cloudbreak. It runs only when it is asked for by name. |

Behaviour that needs time or a broken peer was checked with a throwaway script that is not in the repository, on this revision and on the one before: 504 after 60 seconds without an answer, 408 for a body that never ends, the close of an idle connection, 502 for a dead backend, a backend that closes its connection after every answer, 413 at 1 MiB plus one byte, a client that leaves in the middle of a plain or a compressed answer, and a stop on `SIGTERM` with a request in flight. All 26 checks passed.

## Proxying

### Throughput and latency

One worker on one core. Each row is the median of three runs. The router and the naive version ran in turn.

| Scenario | Router, requests/s | Naive, requests/s | Difference | Router p50 | Router p99 | Naive p50 | Naive p99 |
|---|---|---|---|---|---|---|---|
| `single` | 84,253 | 68,604 | +23% | 756 µs | 1.05 ms | 938 µs | 1.30 ms |
| `mix` | 83,108 | 69,422 | +20% | 770 µs | 1.10 ms | 929 µs | 1.35 ms |
| `medium` | 75,833 | 62,297 | +22% | 825 µs | 1.16 ms | 1.03 ms | 1.41 ms |
| `large` | 3,166 | 2,132 | +48% | 19.72 ms | 26.12 ms | 29.89 ms | 40.68 ms |
| `batch` | 30,778 |  |  | 2.02 ms | 3.00 ms |  |  |

The naive version has no batch splitting: it sends the whole batch to one backend. Its `batch` row would count less work, so there is none.

To see what the setup itself can do, the load generator also ran against one mock backend with no router in between: 329,000 to 390,000 requests per second in 4 runs.
The mock and the load generator are not the limit in the rows above.

### What one request costs

`perf stat` counts for the router process, divided by the number of requests. Scenario `mix`.

| Per request | Router, user | Naive, user | Router, kernel | Naive, kernel |
|---|---|---|---|---|
| Instructions | 32,432 | 50,542 | 37,582 | 37,665 |
| Cycles | 17,482 | 27,130 | 28,294 | 31,012 |
| L1 data cache misses | 384 | 561 | 509 | 649 |
| Last-level cache misses | 12.2 | 26.9 | 24.2 | 51.4 |
| Branch misses | 19.7 | 62.7 | 66.3 | 87.4 |

The kernel columns are close: both versions make the same system calls.
The difference is in user space, and that is the part a router can decide.
The last-level cache is shared by all cores of this CPU, the load generator and the mocks included, so its miss counts move from run to run. The L1 numbers are stable.

System calls per request, counted with `strace -c` over a whole run of the `mix` load:

| System call | Calls per request |
|---|---|
| `recvfrom` | 2.00 |
| `writev` | 2.00 |
| `epoll_wait` | 0.50 |
| `mprotect` | 0.01 |

One request is read from the client, written to the backend, read from the backend and written to the client.
`epoll_wait` returns at most four sockets (see [design.md](design.md#small-batches-of-socket-events)), and a request brings two readable sockets, so a busy worker makes about one call for two requests. `strace` slows the router down several times, so read the `epoll_wait` row as a lower bound.

### Where the time goes

![flamegraph of the mix scenario](flamegraph.svg)

The flamegraph is `perf record` at 2999 Hz over the worker under the `mix` load, drawn with `inferno`.
Open the SVG file itself to zoom and search.
`scripts/breakdown.py` groups the same samples:

```text
kernel 62.3%  user 37.7%
   26.6%  kernel send: tcp transmit
   20.5%  kernel send: loopback delivery to the peer socket
   11.6%  user tokio
   11.0%  user hyper
    7.2%  kernel receive
    3.4%  user http
    3.4%  kernel epoll
    3.3%  user router: the rest
    3.0%  user memcpy
    2.6%  kernel other
    2.1%  user bytes
    2.0%  user allocator
    1.8%  kernel send: wake the peer process
    1.0%  user httparse
    0.3%  user router: scan + table
    0.2%  kernel interrupts
```

The same grouping for the `large` scenario: kernel 95%, user 5%.
With 1 MiB answers the router only moves bytes between two sockets.
Three kernel functions take most of it: copying the answer out of the socket buffer into the router's read buffer (35% of all samples, `_copy_to_iter`), copying it into the socket buffer of the client (12%, `_copy_from_iter`) and clearing fresh pages for socket buffers (12%, `kernel_init_pages`: this kernel runs with `init_on_alloc`).
The first copy costs almost three times the second for the same bytes. The likely reason: the mock wrote them on another core, so they are not in the cache of the router's core. That reading was not tested.

### Two workers

| Workers | Scenario | Requests per second | p50 | p99 | Share of a core each worker used |
|---|---|---|---|---|---|
| 1, on CPU 0 | `mix` | 82,423 | 774 µs | 1.05 ms | 1.00 |
| 2, on CPUs 0 and 2 | `mix` | 157,522 | 372 µs | 1.04 ms | 0.96, 0.97 |
| 1, on CPU 0 | `single` | 82,852 | 760 µs | 1.06 ms | 1.00 |
| 2, on CPUs 0 and 2 | `single` | 162,758 | 396 µs | 877 µs | 0.97, 0.96 |
| 1, on CPU 0 | `pool`, node lists of `configs/pool.yaml` | 79,902 | 782 µs | 1.20 ms | 1.00 |
| 2, on CPUs 0 and 2 | `pool`, node lists of `configs/pool.yaml` | 165,936 | 378 µs | 662 µs | 0.99, 0.99 |

The load generator uses CPUs 4–11 in all rows. Every row is the mean of two runs. The last column is the rate of `router_thread_cpu_seconds_total` of each worker thread, read from `/metrics` every 0.4 seconds during the run: 1.00 is a full core.

Two workers give 1.91 times the rate of one worker for `mix`, 1.96 times for `single` and 2.08 times for `pool`.

- In `mix` and `single` the two workers are not full. They had nothing to do for 3 to 4% of the time, so in these rows the load generator and the mocks are the limit, not the router.
- In `pool` both workers are full, and the rate is a little more than twice the rate of one worker. No reason is known for the part above two. The two runs with one worker differ by 4%, which is as much.
- In `pool` each worker chooses a node on its own. The three Cloudbreak mocks are equal and got 619,912, 630,123 and 613,101 requests in one run.

### Build variants

Scenario `mix`, the median of three runs taken in turn, so that heat and turbo hit every build alike.

| Build | Requests per second | User-space instructions per request |
|---|---|---|
| This repository: fat LTO, one codegen unit, `panic = "unwind"` | 83,532 | 31,341 |
| Cargo's release defaults: no LTO, 16 codegen units | 79,118 | 35,463 |
| This repository with `panic = "abort"` | 86,709 | 29,155 |
| This repository with profile-guided optimization | 88,724 | 23,836 |

mimalloc was tried on an earlier revision and gave under 1% more requests per second, so the glibc allocator stays.

### Micro benchmarks

```text
extract the method, ns                   scan   serde borrowed    serde Value
getSlot, 55 B                            34.7             95.5          279.8
getAccountInfo, 129 B                    34.4            139.5          488.4
sendTransaction, 1731 B                  34.7            302.8          720.0
getMultipleAccounts, 4668 B              35.6           1091.1         6094.0
same, method last, 4668 B               765.4           1073.7         5967.3

route lookup, ns                        table          HashMap       BTreeMap
caches warm                              11.0             12.3           21.7
L1 evicted                               21.5             30.8           25.6
L1 and L2 evicted                        44.4             41.8           37.5

choose a node, ns                      1 node    3 nodes    8 nodes   64 nodes
every node measured                       3.2        6.6       15.8      132.5

per request, ns                          cost
update the latency estimate              31.3
answers 12 µs apart                       1.6
record into a histogram                   2.7
read the clock                           18.6

signature index for 600 slots, 64 MiB: hit 62.0 ns, miss 65.6 ns, kept 100.00% at 512 signatures per slot

compress 1048576 B                       gzip        gzip MB/s           zstd      zstd MB/s
level 1, ratio                           2.74              350           5.98           1166
level 2, ratio                           3.57              238           6.45            890
level 3, ratio                           3.61              176           6.39            797
level 4, ratio                           3.63              168           6.37            659
level 5, ratio                           3.66              142           6.41            263
level 6, ratio                           3.67              126           6.46            224
```

Every number is the median of three runs of the benchmark.
`scan` is the scanner of this repository. `serde borrowed` is `serde_json` into a struct that borrows only `method`. `serde Value` is a full JSON tree.
`table` is the route table of this repository.
The cold rows read a block of memory between the lookups to push the table out of the cache, and subtract the cost of an empty loop.
The `choose a node` row times the scan over the nodes of one backend. The `per request` rows are what the node choice and the metrics add to a request: the clock is read four times and a histogram is written twice. The estimate of a node is updated when its last update is a millisecond old, and an answer that comes sooner pays the `12 µs apart` row.
The `compress` rows time one-shot compression of the 1 MiB mock answer at levels 1 to 6.

Before the timing starts, the benchmark checks the code against other implementations:

- every prefix of every sample body, batches and malformed inputs go through the scanner and through `serde_json`, and both must agree;
- the choice of a node goes through its rules one by one: new nodes in turn, the fastest node, requests in flight, the rest after a failure, one trial at a time, a heavy answer that moves the estimate by a factor, and an estimate that expires;
- the signature index is filled with 307,200 random signatures and must return every one of them, never a wrong place and never a stranger;
- a stored compressed answer with its appended tail must decode to the plain answer, for gzip and zstd, for three answer sizes and for tails of 1, 40 and 65,535 bytes, and a tail of 65,536 bytes must be refused.

### Allocations

Counted with `valgrind --tool=dhat` under the `mix` load: the router makes 8.0 heap allocations per request, the naive version 39.0.
All of the router's sites are inside hyper, tokio, `bytes` and `Vec`: two 8 KiB read buffers, one per direction (hyper gives the bytes it has read to the body and takes a fresh buffer), three small blocks for the channels between the two connection tasks, one 128-byte vector and two 40-byte buffer handles.
When the router compresses an 8 KiB answer, it is 10 allocations per request with zstd and 12 with gzip: the output buffer, which grows twice with gzip, and with zstd the 32 KiB staging buffer of the `zstd` crate's writer. The encoders themselves are reused.

## Compression

### How well answers compress

The real answers come from the public endpoint `https://api.mainnet-beta.solana.com`: one `getBlock` of slot 485,417,100 as JSON and as `base64`, and `getTransaction`-shaped answers cut out of it. The block has 177 transactions. Their answers are 1.3 KB to 24.6 KB, the median is 6.9 KB.
Ratio at level 1, the level the router streams with:

| Answer | gzip | zstd |
|---|---|---|
| `getBlock`, JSON, 1.44 MB | 2.90 | 5.50 |
| `getBlock`, `base64`, 1.33 MB | 2.68 | 5.50 |
| `getTransaction`, 2.0 KB | 1.37 | 1.66 |
| `getTransaction`, 6.9 KB | 2.45 | 3.01 |
| `getTransaction`, 8.1 KB | 1.91 | 2.37 |
| `getTransaction`, 24.6 KB | 2.90 | 3.66 |
| mock, 1 MiB | 2.74 | 5.98 |
| mock, 8 KiB, through the router | 1.99 | 2.66 |

The mock answers were tuned to land near the real ones. They are random records with a share of repeats, not real data.

All levels on the real `getBlock` JSON, one core:

| Level | gzip ratio | gzip MB/s | zstd ratio | zstd MB/s |
|---|---|---|---|---|
| 1 | 2.90 | 364 | 5.50 | 1092 |
| 2 | 3.61 | 230 | 5.95 | 904 |
| 3 | 3.79 | 179 | 6.05 | 790 |
| 4 | 3.87 | 170 | 6.04 | 699 |
| 5 | 3.96 | 142 | 6.21 | 301 |
| 6 | 3.99 | 133 | 6.32 | 264 |

### What it costs

One worker, 64 connections, every request with the same `Accept-Encoding`. Mean of two runs.

| Scenario | Answer | Answers per second | Bytes on the wire per answer | Ratio | User cycles per answer | Kernel cycles per answer | User L1 misses per answer | CPU per answer, µs |
|---|---|---|---|---|---|---|---|---|
| `medium` | plain | 74,590 | 8,290 | 1.00 | 17,448 | 33,241 | 442 | 13 |
| `medium` | gzip | 24,987 | 4,159 | 1.99 | 111,921 | 38,530 | 3,761 | 40 |
| `medium` | zstd | 34,260 | 3,116 | 2.66 | 74,029 | 36,393 | 3,472 | 29 |
| `large` | plain | 2,858 | 1,048,704 | 1.00 | 56,085 | 1,090,992 | 941 | 350 |
| `large` | gzip | 198 | 381,997 | 2.75 | 16,948,680 | 1,502,790 | 452,468 | 5,063 |
| `large` | zstd | 546 | 175,658 | 5.97 | 5,853,277 | 867,591 | 307,905 | 1,830 |

Reading the table:

- An 8 KiB answer costs the worker about 2.2 times more CPU with zstd than plain, and about 3.0 times more with gzip.
- For 1 MiB answers the worker is the limit, not the network: on loopback bytes are almost free. On a real link the smaller answer wins as soon as the link is slower than the compressor.
- A 1 MiB answer costs 1.83 ms of CPU with zstd here. The same megabyte takes 0.90 ms in the micro benchmark, and moving a plain answer takes 0.35 ms. The rest is the price of taking turns: 64 answers are compressed in steps of 8 KiB one after another, and the tables of an encoder are likely out of the cache when its next turn comes (308,000 L1 misses per answer). With answers of a few kilobytes there are no turns.
- If the load balancer in front compresses, or the clients sit in the same data centre, `compress: false` gives the plain rows back.

System calls per request with 8 KiB answers:

| Answer | `recvfrom` | `writev` | `epoll_wait` |
|---|---|---|---|
| plain | 2.00 | 2.00 | 0.50 |
| gzip | 2.00 | 2.00 | 0.50 |
| zstd | 2.00 | 2.00 | 0.50 |

A compressed answer of this size leaves in one `writev`, like a plain one.

Where the time goes with 8 KiB answers and zstd:

```text
kernel 32.9%  user 67.1%
   47.8%  user compression
   12.5%  kernel send: tcp transmit
    9.8%  kernel send: loopback delivery to the peer socket
    6.2%  kernel receive
    5.4%  user hyper
    5.1%  user tokio
    2.2%  user memcpy
    1.8%  user http
    1.7%  kernel epoll
    1.5%  user router: the rest
    1.4%  user allocator
    1.3%  kernel send: wake the peer process
    1.2%  user bytes
    1.2%  kernel other
    0.5%  user httparse
    0.3%  kernel interrupts
    0.1%  user router: scan + table
```

### One worker, large and small answers together

Four connections download 1 MiB answers while four connections send small requests to the same worker.
This is the case that decided how compression runs on the worker, see [design.md](design.md#one-slow-answer-must-not-stop-the-worker).
The rows with a step size other than 8 KiB come from builds that differ from the repository in that one constant.

| 1 MiB answers | Step | 1 MiB answers per second | Small requests per second | Small p50 | Small p99 | Small p99.9 |
|---|---|---|---|---|---|---|
| none |  |  | 76,000 | 48 µs | 104 µs |  |
| plain |  | 3,604 | 8,622 | 453 µs | 1.12 ms |  |
| gzip | no steps | 300 | 390 | 10.94 ms | 19.89 ms | 23.81 ms |
| gzip | 4 KiB | 250 | 8,290 | 472 µs | 736 µs | 1.04 ms |
| gzip | 8 KiB | 260 | 4,448 | 885 µs | 1.40 ms | 1.91 ms |
| gzip | 16 KiB | 280 | 2,518 | 1.60 ms | 2.40 ms | 2.88 ms |
| zstd | no steps | 773 | 953 | 4.66 ms | 7.77 ms | 9.39 ms |
| zstd | 4 KiB | 568 | 14,380 | 230 µs | 826 µs | 1.17 ms |
| zstd | 8 KiB | 602 | 8,389 | 466 µs | 1.11 ms | 1.65 ms |
| zstd | 16 KiB | 678 | 5,617 | 666 µs | 1.33 ms | 1.80 ms |

The first row is one run. All other rows are means of two runs. The first two rows have no p99.9 column.

## Head cache

These runs use the `head` feature and a live Yellowstone gRPC stream of Solana mainnet, 24 December 2026.
The config keeps 600 slots and uses 2 encoder threads.
The router process may use three CPUs. The worker is pinned to one of them. The encoder threads and the stream thread are not pinned.

### Are the answers right

`scripts/compare.py` asks the router and a reference endpoint the same questions and compares the JSON values.
The reference was the public endpoint `https://api.mainnet-beta.solana.com`.

| Question | Variants |
|---|---|
| `getBlock` | signatures only; full JSON at `confirmed` and at `finalized`; `base64`; `jsonParsed`; `accounts`; `none` |
| `getTransaction` | `json` at `confirmed` and at `finalized`; `base64`; `jsonParsed` |

Every question is asked three times: plain, with `Accept-Encoding: gzip` and with `zstd`. The script decodes gzip with Python and zstd with the `zstd` command line tool, so the router's hand-made stream ends are read by decoders that share no code with it.

Result: 186 answers from memory were compared with the reference and 0 differ. That is 62 questions about two blocks, each asked plain, with gzip and with zstd. None of them had to come from the backend, and none was skipped.
An answer counts only when the hit counter of the cache went up, so every compared answer came from memory and not from the backend.

The mainnet blocks of that day contain version 1 transactions.
A request with `maxSupportedTransactionVersion: 0` fails for such a block on any RPC node, so the tools ask with version 1.

### What it costs

| | |
|---|---|
| Stream | 4.6 slots per second and 1.89 MB per slot on the wire, 70 Mbit/s. The endpoint did not compress: the same slots are 1.84 MB each in memory. |
| Memory | 1.84 MB per slot, 1.1 GB for 600 slots, plus 64 MiB for the signature index. Resident memory of the process after 173 seconds, with the ring full: 1.10 GB, at most 1.32 GB while `getBlock` answers were stored. |
| CPU for the stream | 11% of one core on the stream thread in a 90-second window, 10% in an idle minute of another run |

### Throughput

| Scenario | `Accept-Encoding` | Requests per second | Answered from memory | Answers from memory per second | MiB/s on the wire | p50 | p99 |
|---|---|---|---|---|---|---|---|
| `block` | plain | 1,878 | 100.0% | 1,878 | 6,317 | 33.62 ms | 57.30 ms |
| `block` | gzip | 10,568 | 100.0% | 10,566 | 6,709 | 5.96 ms | 8.89 ms |
| `block` | zstd | 15,208 | 100.0% | 15,207 | 6,576 | 4.09 ms | 6.40 ms |
| `transaction` | plain | 82,500 | 5.9% | 4,827 | 62 | 760 µs | 1.16 ms |
| `transaction` | gzip | 71,945 | 6.9% | 4,965 | 39 | 860 µs | 1.60 ms |
| `transaction` | zstd | 75,775 | 7.6% | 5,739 | 38 | 820 µs | 1.39 ms |

One worker, 64 connections, mean of two runs.

How to read the rows:

- `block`: a stored answer leaves in one `writev`. The limit is the kernel copying megabytes to the socket: the median full answer of that hour was 2.4 MB. The first request for a block starts the encoding and goes to the backend. For the eight blocks of a run that happens in the warm-up second, so the measured window shows the answers from memory.
- `block` with gzip or zstd: the stored answer is already compressed, and no encoder runs per request. The byte rate on the wire stays the same, so the worker serves about 5.6 times more answers per second with gzip and about 8 times more with zstd. Every run asks for the eight newest blocks, so the rows do not hold the same blocks.
- `transaction`: every answer is encoded on demand. Two encoder threads gave 4,600 to 12,300 answers per second in four plain runs: each run picks new transactions, and some cost many times more than others. All other requests go to the backend at once, so the total rate stays the rate of plain proxying.
- `transaction` with gzip or zstd: the worker compresses each answer from memory itself, so the total rate drops as in the [Compression](#compression) section.

Latency of a `getTransaction` answer from memory, one connection: p50 67 µs, p99 1.65 ms, 4,612 answers per second. The mean is far above the median because a few transactions with long instruction data cost milliseconds to encode.

Cost of the first `getBlock` for a block, measured as the time from the request to the stored answer:

| Shape | Blocks | Median | Fastest | Slowest | Median size of the answer |
|---|---|---|---|---|---|
| full JSON | 20 | 96 ms | 56 ms | 153 ms | 2.42 MB |
| `base64` | 20 | 36 ms | 22 ms | 88 ms | 2.21 MB |
| `jsonParsed` | 20 | 108 ms | 68 ms | 169 ms | 3.61 MB |
| `transactionDetails: accounts` | 20 | 13 ms | 10 ms | 25 ms | 1.91 MB |
| signatures only, no rewards | 20 | 5 ms | 4 ms | 12 ms | 0.03 MB |

A later request for the same block and options is answered from memory: 0.65 ms at the median for 2.42 MB, measured by a Python client that reads the whole answer.

System calls of the worker per `getTransaction` answer from memory: 1.45 `epoll_wait`, 0.99 `writev`, 0.99 `recvfrom`, 0.65 `write`, 0.35 `futex`. The `write` and `futex` calls wake an encoder thread.

### Where the time goes for a `getTransaction` answer

![flamegraph of the transaction scenario](flamegraph-head.svg)

The profile covers the whole process under the `transaction` load. By thread: the two encoder threads 63%, the worker 35%, the stream thread 2%.
The worker also proxies every request that found no free encoder, so its part looks like the `mix` profile above.

```text
kernel 22.3%  user 77.7%
   52.4%  user bs58
    9.1%  kernel send: tcp transmit
    7.1%  kernel send: loopback delivery to the peer socket
    4.5%  user tokio
    4.2%  user hyper
    3.3%  user allocator
    3.1%  user solana_address
    2.5%  kernel receive
    1.7%  user solana_signature
    1.6%  user serde_json
    1.5%  user memcpy
    1.5%  kernel epoll
    1.2%  user bytes
    1.1%  user http
    0.9%  user router: the rest
    0.9%  kernel other
    0.8%  kernel send: wake the peer process
    0.7%  user prost
    0.5%  user router: scan + table
    0.4%  user httparse
    0.4%  kernel interrupts
    0.4%  user solana_storage_proto
    0.1%  user solana_hash
    0.1%  user solana_transaction_status_client_types
```

On the encoder threads 84% of the time is the base58 encoding of instruction data inside `solana-transaction-status`.
The `bs58` crate encodes with a loop that is quadratic in the length of the input.
The router adds almost nothing here. A faster base58 in the encoder would lower the cost of an answer several times.

## Several nodes and metrics

The comparison of the rules for choosing a node is in [design.md](design.md#several-nodes-choosing-by-latency). This section measures what the choice and the metrics cost, and what a client sees when a node fails.

### What they cost

The router of the commit before node lists and metrics against the router with both, on the same config with one node per backend. The two binaries ran in turn: 5 load runs of `mix` and 5 of `single` each, then three runs of each under `perf stat`. The table shows medians.

|  | Before | With node lists and metrics | Difference |
|---|---|---|---|
| `mix`: requests per second | 83,446 | 82,124 | -1.6% |
| `mix`: p99 | 1.07 ms | 1.08 ms |  |
| `mix`: user-space instructions per request | 31,255 | 32,377 | +3.6% |
| `mix`: user-space cycles per request | 16,746 | 17,499 | +4.5% |
| `mix`: kernel cycles per request | 28,022 | 28,467 | +1.6% |
| `mix`: user-space L1 data cache misses per request | 338 | 380 | +12.4% |
| `single`: requests per second | 85,256 | 83,914 | -1.6% |
| `single`: p99 | 1.10 ms | 1.07 ms |  |
| `single`: user-space instructions per request | 31,288 | 32,411 | +3.6% |
| `single`: user-space cycles per request | 16,564 | 17,149 | +3.5% |
| `single`: kernel cycles per request | 27,746 | 28,085 | +1.2% |
| `single`: user-space L1 data cache misses per request | 335 | 370 | +10.2% |

A request runs 1,120 more user-space instructions (+3.6%) and takes 750 more user-space cycles. A profile of both binaries puts about 600 of the instructions into the four readings of the clock. The rest is two histogram records, the counters of the node, the choice, and a reply that is moved once more.
The rate changed by −1.6% in both scenarios. Two runs of one binary differ by a few percent on this laptop, so the instruction and miss counts are the better measure.

A `GET /metrics` with all 58 method histograms filled is 1,924 lines and 138 KiB, or 13 KiB with gzip. One scrape over a new connection takes 1,747 µs of the CPU of the worker that got it, against 150 µs for a `GET /health`. Measured as the CPU time of the worker thread over 200 requests with `curl`.

### When a node fails

Three equal Cloudbreak mocks, each answering after 2 ms. One worker, 64 connections, the `pool` scenario for 30 seconds. `scripts/pool.sh` breaks the third node in four ways.

| Mode | The third node | Requests/s | Failed requests | p99.9 | Slowest request | Requests it got | Failures counted | Sent again to another node |
|---|---|---|---|---|---|---|---|---|
| `steady` | works | 17,993 | 0 | 6.66 ms | 8.82 ms | 186,033 | 0 | 0 |
| `down` | was never started | 17,342 | 0 | 6.54 ms | 8.66 ms | 4 | 4 | 4 |
| `dead` | is killed after 3 seconds | 17,481 | 21 | 6.41 ms | 9.20 ms | 17,899 | 23 | 2 |
| `frozen` | is stopped for 5 seconds after 3 seconds | 16,754 | 0 | 6.70 ms | 5.00 s | 94,639 | 0 | 0 |
| `sick` | answers `503` to everything | 17,334 | 3 | 6.64 ms | 13.11 ms | 24 | 24 | 0 |

The load generator counts the 30 seconds after its warm-up second. The counters of the node cover the whole run.

- `down`: no request failed. The 4 requests the node got are its trials, one every 10 seconds. None of them could connect, and each went to another node.
- `dead`: 21 requests got a `502`. They were in flight on the node when it was killed. They had been sent, and a sent request is not repeated. The 2 trials after that could not connect and went to another node.
- `frozen`: no request failed. The requests that were in flight on the node when it stopped waited the 5 seconds. A repeat of this run with the histogram of the node saved at the end counted 22 of them, about a third of the 64 connections. After such late answers the router left the node alone for 10 more seconds, until its estimate was too old. So the node got 94,639 requests where each of the others got about 212,000.
- `sick`: the router passes the `503` on. 3 requests of the measured seconds got one: the trials, one every 10 seconds. 21 more got one in the first moments of the run: a worker without any estimate sends its first requests to all nodes in turn.

## What these numbers do not say

- **Loopback.** Client, router and backends share one machine and one kernel. On loopback the sender's system call also delivers the packet to the receiving socket. 20% of the router's CPU time is this delivery, which a real network card would take off the router. Loopback also makes bytes cheap, which hides the gain of compression.
- **This kernel.** The laptop has nftables and connection tracking loaded, and they look at loopback packets too: 8% of the router's CPU time under `mix`. The kernel also clears every fresh page (`init_on_alloc`), which is the `kernel_init_pages` share of the `large` profile. A server set up without them gives the router more of its core.
- **Instant backends.** A mock answers in microseconds. A real backend takes milliseconds, and then the router's share of the latency of a request is much smaller than here.
- **One laptop.** Turbo and temperature move the results. Two runs of one scenario differ by up to 13%.
- **HTTP only.** No TLS, no HTTP/2 and no real network in front.
- **Head cache.** The encoder threads were not pinned. Their throughput changes with the transactions in the sampled blocks.

## Repeat it

Tools: `perf`, `strace`, `valgrind`, [`inferno`](https://github.com/jonhoo/inferno) for flamegraphs, [`cargo-pgo`](https://github.com/Kobzol/cargo-pgo) for the optional PGO build.

Throughput and latency of the router, then of the naive version:

```bash
scripts/bench.sh load
```

```bash
ROUTER=baseline scripts/bench.sh load
```

Hardware counters per request:

```bash
SCENARIO=mix scripts/bench.sh counters
```

The same with compressed answers:

```bash
ENCODING=zstd SCENARIO=medium scripts/bench.sh counters
```

Flamegraph and the grouped table. The result goes to `docs/flamegraph.svg`:

```bash
scripts/bench.sh flamegraph
```

Micro benchmarks. Add `--features head` for the signature index. `ANSWER=file` runs the compression rows on that file instead of the mock answer:

```bash
cargo bench -p bench --bench micro
```

PGO build. The script prints the path of the optimized binary:

```bash
scripts/pgo.sh
```

Three Cloudbreak nodes and two Superbank nodes from `configs/pool.yaml`, with the check, a load run and the node counters of `/metrics` at the end:

```bash
scripts/pool.sh steady
```

The same with the third Cloudbreak node never started, killed during the run, stopped for a while with `SIGSTOP`, or answering 503:

```bash
scripts/pool.sh down
```

```bash
AFTER=3 scripts/pool.sh dead
```

```bash
AFTER=3 FREEZE=3 scripts/pool.sh frozen
```

```bash
scripts/pool.sh sick
```

Nodes that differ: a delay per node in milliseconds, and the number of requests a node serves at a time:

```bash
DELAYS="1 2 8" LIMIT=8 scripts/pool.sh steady
```

Head cache against a Yellowstone gRPC endpoint. Put a `head` section into the config first:

```bash
HEAD=1 CONFIG_PATH=configs/head.yaml ROUTER_CPUS=0,2,4 LOAD_CPUS=6-11 scripts/bench.sh load
```

Head cache answers against a reference RPC endpoint, with the router running:

```bash
ROUTER=http://127.0.0.1:8899 REFERENCE=https://api.mainnet-beta.solana.com scripts/compare.py
```

Variables of `scripts/bench.sh`:

| Variable | Default | Meaning |
|---|---|---|
| `ROUTER` | `solana-rpc-router` | Binary to measure. `baseline` is the naive version. |
| `ROUTER_BIN` | unset | Path of a router binary built elsewhere, for example by `scripts/pgo.sh`. |
| `CONFIG_PATH` | `configs/bench.yaml` | Config of the router, the mocks and the load generator. |
| `ROUTER_CPUS`, `BACKEND_CPUS`, `LOAD_CPUS` | `0`, `12-19`, `2-11` | CPU sets. Change them to fit the machine. |
| `SCENARIO` | all | One scenario of the table above. |
| `CONNECTIONS`, `SECONDS` | `64`, `10` | Load shape. |
| `ENCODING` | unset | `Accept-Encoding` of every request: `gzip` or `zstd`. |
| `TARGET` | the `listen` address | Where the load goes. A backend address measures the mock alone. |
| `HEAD` | unset | Build and run with the `head` feature. |
| `EVENTS` | cycles, instructions, cache and branch misses | Counters of the `counters` mode. |
| `EVENT`, `OUTPUT` | `cycles`, `docs/flamegraph.svg` | Sampled event and file of the `flamegraph` mode. |

Variables of `scripts/pool.sh`, next to `ROUTER_BIN`, `CONFIG_PATH`, the CPU sets, `SCENARIO`, `CONNECTIONS` and `SECONDS` from above:

| Variable | Default | Meaning |
|---|---|---|
| `DELAYS` | `0 0 0` | Milliseconds each of the three Cloudbreak mocks waits before an answer. |
| `LIMIT` | unlimited | Requests a mock serves at a time. |
| `HEAVY_MS` | `0` | Extra milliseconds before a `getProgramAccounts` answer. |
| `AFTER` | `3` | Seconds of load before the node is killed or stopped. |
| `FREEZE` | `3` | Seconds the node stays stopped in the `frozen` mode. |
