# Benchmarks

What was measured, on what, and how to measure it again.
The reasons behind the design are in [design.md](design.md).

All numbers come from one laptop and one loopback interface.
Compare them with each other. Do not read them as what a server in a data centre will do.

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
| Three mock backends | 12–19 | The efficiency cores, away from the router. |
| Load generator | 2–11 | The other performance cores. |

The parts live in [`services/bench`](../services/bench):

- `backends` starts three mock services on the three backend addresses. Each one answers a call with a JSON-RPC result of about 350 bytes that names the backend and the method. A `getMultipleAccounts` with id 2 gets an 8 KiB result, a `getBlock` with id 1 gets a 1 MiB result. The filler of these results is generated so that it compresses about as well as real answers do, see [Compression](#compression). A mock compresses nothing itself, with one exception: when `Accept-Encoding` starts with `deflate`, it answers with `deflate`. The check uses this to see that the router passes a compressed answer on untouched.
- `check` sends 84 cases through the router and compares every answer. It runs before every load run, and a run with a failed case stops. The cases:
  - 56 for routing: every method of the three lists reaches its backend, and an unknown method reaches the fallback;
  - 7 for odd bodies: a second `method` key inside `params`, nested objects, a body that is not JSON, a missing `method`, a `method` that is not a string, cut-off JSON, a `getBlock` with a 1 MiB answer;
  - 5 for batches: one backend; three backends with a notification and a non-object inside; an empty batch; two batches that hold only notifications;
  - 5 for HTTP: `GET` gets 405, `GET /health`, a chunked body, two pipelined requests, a `Content-Length` over the limit gets 413;
  - 11 for compression: a 1 MiB answer comes back as gzip for `br, gzip`, and as zstd for `gzip;q=0, zstd` and for `gzip, zstd;q=0.5`, each decoded and compared with the plain answer; for `deflate, gzip` the answer that the mock compressed arrives untouched; a small answer stays plain; a gzip and a zstd request body are routed; a `br` request body gets 415; a body that unfolds over the limit gets 413; a broken body gets 400; a gzip batch for three backends comes back merged as zstd.
- `load` opens 64 keep-alive connections. Each connection sends the next request when the answer to the previous one has arrived. One second of warm-up, then ten seconds of measurement. With `ENCODING=gzip` or `ENCODING=zstd` every request carries that `Accept-Encoding`. The load generator does not decompress, and its MiB/s column counts bytes on the wire. Of its last two columns, `cached` is the number of answers the head cache gave in the ten seconds, and `total` is every request sent, warm-up included.
- `baseline` is the naive router to compare with: the default multi-thread tokio runtime, the pooled client of `hyper-util`, a full `serde_json::Value` parse of every body, a `HashMap<String, Backend>` and a response that is collected before it is sent. It reads the same config, so it also runs one thread.
- `benches/micro.rs` times the scanner, the route table, the signature index and the compression levels alone.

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

Behaviour that needs time or a broken peer was checked once with a throwaway script that is not in the repository: 504 after 60 seconds without an answer, 408 for a body that never ends, the close of an idle connection, 502 for a dead backend, a backend that closes its connection after every answer, 413 at 1 MiB plus one byte, a client that leaves in the middle of a plain or a compressed answer, and a stop on `SIGTERM` with a request in flight. All 26 checks passed.

## Proxying

### Throughput and latency

One worker on one core. Each row is the median of three runs. The router and the naive version ran in turn.

| Scenario | Router, requests/s | Naive, requests/s | Difference | Router p50 | Router p99 | Naive p50 | Naive p99 |
|---|---|---|---|---|---|---|---|
| `single` | 83,156 | 68,714 | +21% | 764 µs | 1.01 ms | 943 µs | 1.30 ms |
| `mix` | 83,631 | 69,236 | +21% | 762 µs | 1.10 ms | 938 µs | 1.27 ms |
| `medium` | 74,496 | 61,840 | +20% | 851 µs | 1.16 ms | 1.04 ms | 1.44 ms |
| `large` | 3,297 | 2,328 | +42% | 18.78 ms | 23.78 ms | 27.75 ms | 34.95 ms |
| `batch` | 31,129 |  |  | 2.01 ms | 2.91 ms |  |  |

The naive version has no batch splitting: it sends the whole batch to one backend. Its `batch` row would count less work, so there is none.

To see what the setup itself can do, the load generator also ran against one mock backend with no router in between: 304,000 to 418,000 requests per second in 4 runs.
The mock and the load generator are not the limit in the rows above.

### What one request costs

`perf stat` counts for the router process, divided by the number of requests. Scenario `mix`.

| Per request | Router, user | Naive, user | Router, kernel | Naive, kernel |
|---|---|---|---|---|
| Instructions | 31,267 | 50,534 | 37,541 | 37,662 |
| Cycles | 17,231 | 26,461 | 29,281 | 29,656 |
| L1 data cache misses | 349 | 557 | 504 | 630 |
| Last-level cache misses | 11.8 | 15.3 | 24.6 | 28.6 |
| Branch misses | 26.5 | 60.4 | 89.4 | 81.1 |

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
kernel 62.6%  user 37.4%
   26.3%  kernel send: tcp transmit
   21.1%  kernel send: loopback delivery to the peer socket
   11.9%  user tokio
   11.4%  user hyper
    7.0%  kernel receive
    3.6%  kernel epoll
    3.3%  user http
    3.2%  user memcpy
    2.6%  kernel other
    2.4%  user bytes
    2.0%  user router: the rest
    1.9%  kernel send: wake the peer process
    1.8%  user allocator
    1.0%  user httparse
    0.3%  user router: scan + table
    0.2%  kernel interrupts
```

The same grouping for the `large` scenario: kernel 95%, user 5%.
With 1 MiB answers the router only moves bytes between two sockets.
Three kernel functions take most of it: copying the answer out of the socket buffer into the router's read buffer (35% of all samples, `_copy_to_iter`), copying it into the socket buffer of the client (13%, `_copy_from_iter`) and clearing fresh pages for socket buffers (12%, `kernel_init_pages`: this kernel runs with `init_on_alloc`).
The first copy costs almost three times the second for the same bytes. The likely reason: the mock wrote them on another core, so they are not in the cache of the router's core. That reading was not tested.

### Two workers

| Workers | Scenario | Requests per second | p50 | p99 |
|---|---|---|---|---|
| 1, on CPU 0 | `mix` | 79,479 | 777 µs | 1.23 ms |
| 2, on CPUs 0 and 2 | `mix` | 143,256 | 393 µs | 1.18 ms |
| 2, on CPUs 0 and 2 | `single` | 151,781 | 403 µs | 1.01 ms |

The load generator uses CPUs 4–11 in all three rows.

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
getSlot, 55 B                            35.2             95.1          267.4
getAccountInfo, 129 B                    36.1            140.9          451.9
sendTransaction, 1731 B                  36.1            297.0          713.5
getMultipleAccounts, 4668 B              36.1           1130.1         5911.3
same, method last, 4668 B               774.1           1138.9         5930.3

route lookup, ns                        table          HashMap       BTreeMap
caches warm                              10.9             12.3           22.7
L1 evicted                               21.5             30.6           26.4
L1 and L2 evicted                        35.4             38.8           34.9

signature index for 600 slots, 64 MiB: hit 55.3 ns, miss 51.2 ns, kept 100.00% at 512 signatures per slot

compress 1048576 B                       gzip        gzip MB/s           zstd      zstd MB/s
level 1, ratio                           2.74              351           5.98           1109
level 2, ratio                           3.57              242           6.45            898
level 3, ratio                           3.61              184           6.39            803
level 4, ratio                           3.63              168           6.37            697
level 5, ratio                           3.66              143           6.41            265
level 6, ratio                           3.67              124           6.46            236
```

`scan` is the scanner of this repository. `serde borrowed` is `serde_json` into a struct that borrows only `method`. `serde Value` is a full JSON tree.
`table` is the route table of this repository.
The cold rows read a block of memory between the lookups to push the table out of the cache, and subtract the cost of an empty loop.
The `compress` rows time one-shot compression of the 1 MiB mock answer at levels 1 to 6.

Before the timing starts, the benchmark checks the code against other implementations:

- every prefix of every sample body, batches and malformed inputs go through the scanner and through `serde_json`, and both must agree;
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
- A 1 MiB answer costs 1.83 ms of CPU with zstd here. The same megabyte takes 0.95 ms in the micro benchmark, and moving a plain answer takes 0.35 ms. The rest is the price of taking turns: 64 answers are compressed in steps of 8 KiB one after another, and the tables of an encoder are likely out of the cache when its next turn comes (308,000 L1 misses per answer). With answers of a few kilobytes there are no turns.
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
kernel 33.0%  user 67.0%
   48.3%  user compression
   12.3%  kernel send: tcp transmit
    9.9%  kernel send: loopback delivery to the peer socket
    6.5%  kernel receive
    5.2%  user tokio
    5.1%  user hyper
    2.2%  user memcpy
    1.9%  user http
    1.8%  kernel epoll
    1.5%  user allocator
    1.3%  user bytes
    1.3%  kernel send: wake the peer process
    1.1%  kernel other
    1.0%  user router: the rest
    0.5%  user httparse
    0.2%  kernel interrupts
    0.2%  user router: scan + table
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

## What these numbers do not say

- **Loopback.** Client, router and backends share one machine and one kernel. On loopback the sender's system call also delivers the packet to the receiving socket. 21% of the router's CPU time is this delivery, which a real network card would take off the router. Loopback also makes bytes cheap, which hides the gain of compression.
- **This kernel.** The laptop has nftables and connection tracking loaded, and they look at loopback packets too: 8% of the router's CPU time under `mix`. The kernel also clears every fresh page (`init_on_alloc`), which is the `kernel_init_pages` share of the `large` profile. A server set up without them gives the router more of its core.
- **Instant backends.** A mock answers in microseconds. A real backend takes milliseconds, and then the router's share of the latency of a request is much smaller than here.
- **One laptop.** Turbo and temperature move the results. Two runs of one scenario differ by up to 16%.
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
