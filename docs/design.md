# Design

This document answers one question: how to build a method router for [Solana RPC 2.0](https://solana.com/upgrades/rpc-v2-0-and-agave-rpc-removal) so that the code is easy to read and a request costs as little as possible.

Every choice below was checked with a measurement, or the text says that it was not. The numbers and the way to repeat them are in [benchmarks.md](benchmarks.md).

## What the router has to do

1. Take a JSON-RPC request over HTTP.
2. Find the method name.
3. Pick one of three backends.
4. Pass the request there and pass the answer back.

Nothing in this list needs the request to be understood, changed or stored.
So the router should look at as few bytes as possible and copy none of them.

Two optional jobs do touch the bytes: compressing an answer for a client that asks for it, and answering `getBlock` and `getTransaction` for the newest slots from memory.
Both stay off the path of a plain request.

## Where the time goes

The first step was to measure what a request costs, before choosing any data structure.
This is the CPU profile of one worker thread under the `mix` load.

| Part | Share of CPU time |
|---|---|
| Kernel: TCP send, TCP receive, epoll | 62.6% |
| HTTP library: hyper, http, httparse | 15.7% |
| Async runtime: tokio | 11.9% |
| Allocator, memcpy, byte buffers | 7.4% |
| Router code | 2.3% |
| of that: finding the method and the route | 0.3% |

Three conclusions follow, and they drive the rest of the design.

1. The kernel decides the speed. One proxied request needs two reads and two writes, and the router does exactly that: `strace` counts 2.00 `recvfrom` and 2.00 `writev` per request. Entering and leaving the kernel is 2.2% of the CPU time. The rest of the kernel share is the TCP stack doing its work, and no other way to call the kernel would remove that.
2. The HTTP machinery is the second cost. The code around it must not add work: no locks, no extra tasks, no extra copies, no allocation of its own.
3. The routing decision is 0.3% of a request. No data structure there can make the service visibly faster. It only has to be small and predictable.

## Decisions

### One thread per core, nothing shared

Options:

- one work-stealing runtime with many threads, the default way to write a tokio service;
- one single-thread runtime per core, each with its own listening socket (`SO_REUSEPORT`).

The second one was chosen.

A connection lives on one core from accept to close.
Its socket buffers, its HTTP state and the upstream connections it uses stay in the cache of that core.
No task moves between threads, so the request path has no mutex and no atomic reference count: the connection pool is a `RefCell<Vec<_>>`, the worker state is a `&'static Worker`.

It is also the easier code to read.
There is no `Arc`, no `Send` bound and no lock order to keep in mind.

The cost: the kernel spreads new connections over the workers by a hash, not by load.
A few very busy connections can load one worker more than the others.
RPC traffic behind a load balancer arrives on many connections, so this evens out.

Measured against a naive version that uses the default runtime, a shared client pool, a full JSON parse and buffered responses: 21% more requests per second on one core, 38% fewer user-space instructions per request and 37% fewer L1 data cache misses in user space.
With two workers on two cores the throughput is 143,256 requests per second, 1.80 times one worker.

### Small batches of socket events

A request passes through two tasks: the task of the client connection reads it, the task of the upstream connection writes it to the backend. The answer goes the same way back.
By default tokio takes up to 1024 ready sockets from epoll and then runs all their tasks in a row.
With 64 busy connections the worker first reads from every ready socket and only later writes the data out.
When the answers are large, the pieces it has read do not fit into the L2 cache together, and each one has to come back from memory when its turn to be written arrives.

The worker asks epoll for at most 4 sockets at a time (`IO_EVENTS_PER_TICK`).
A piece is then read and written out while it is still in the cache.
The price is more `epoll_wait` calls: 0.50 per request under full load instead of 0.10.

|  | 4 sockets per `epoll_wait` | 1024, the default of tokio |
|---|---|---|
| `mix`, requests per second | 82,948 | 80,993 |
| `large`, answers per second | 2,973 | 2,252 |
| Small requests alone on 4 connections, per second | 76,000 | 75,807 |
| Mixed load: small requests per second | 8,622 | 7,619 |
| Mixed load: small requests, p50 | 453 µs | 522 µs |
| Mixed load: small requests, p99 | 1.12 ms | 1.17 ms |
| Mixed load: 1 MiB answers per second | 3,604 | 3,676 |

The `mix` and `large` rows are medians of three runs taken in turn, 64 connections. Mixed load: four connections download 1 MiB answers while four connections send small requests to the same worker. Those rows are means of two runs, and the row with small requests alone is one run.

Small requests gain a little. 1 MiB answers on 64 connections gain a third.
With eight connections a batch is small either way: the 1 MiB answers move at the same rate, and the small requests next to them still gain 13%.
`perf stat` agrees with that reading. Per 1 MiB answer the kernel runs about the same number of instructions with both settings (442,000 and 456,000), but with batches of 1024 it has 1.7 times the last-level cache misses (49,000 against 28,600) and spends 26% more cycles.

The same effect could be made stronger by driving the upstream connection inside the task of the client connection, with no second task at all. That is the largest step left on the request path. It was not built and not measured: it needs a hand-written future around two hyper connections, and that costs more readability than the rest of the service together.

### The connection API of hyper, no framework

A web framework or a ready HTTP client brings a router, middleware layers, boxed bodies and a connection pool behind a mutex.
This service has one handler and three fixed upstreams, so it needs none of that.

It uses `hyper::server::conn::http1` and `hyper::client::conn::http1` directly.
The whole request path is two files that read top to bottom: [proxy.rs](../services/router/src/app/proxy.rs) and [upstream.rs](../services/router/src/app/upstream.rs).

Both sides speak HTTP/1.1 only.
Cloudbreak, Superbank and Agave serve JSON-RPC over HTTP/1.1, and a client that needs HTTP/2 or TLS ends at the load balancer in front.

### Finding the method: a scanner, not a parser

Three ways to get the method name out of a body were measured. Nanoseconds per body:

| Body | Scanner | serde, borrowed struct | `serde_json::Value` |
|---|---|---|---|
| `getSlot`, 55 B | 35 | 95 | 267 |
| `getAccountInfo`, 129 B | 36 | 141 | 452 |
| `sendTransaction`, 1731 B | 36 | 297 | 714 |
| `getMultipleAccounts`, 4668 B | 36 | 1130 | 5911 |
| the same with `method` after `params` | 774 | 1139 | 5930 |

A JSON tree allocates and costs microseconds for a large body.
A serde struct that borrows only `method` still has to walk the whole body.
The scanner in [scan.rs](../services/router/src/app/scan.rs) walks the top-level keys, skips each value without reading into it and stops at `method`.
Client libraries write `method` before `params`, so the cost does not depend on the size of the body.
In the worst case, `method` after a large `params`, strings are skipped with `memchr` and the scanner is still the fastest.

The scanner has 143 lines and no `unsafe`.
The risk of a hand-written scanner is that it disagrees with a real JSON parser.
The micro benchmark therefore starts with a differential check: every prefix of every sample body, batches and odd inputs go to both the scanner and `serde_json`, and the two must agree.

The scanner does not validate JSON.
A broken body goes to the fallback backend, and the backend answers with its own parse error.

The body is never built again from parsed parts, so the backend receives the bytes the client sent.

### The route table: one cache line per method

There are 56 method names.
At start the router searches for a seed with which a multiply-xorshift hash puts every name into its own slot of a 256-slot array.
A slot is 64 bytes: the name, its length and the route.
A lookup is one hash, one slot and one comparison. It never follows a pointer or a collision chain.
The table is built at start and not at compile time because `routes` in the config can change it.

Nanoseconds per lookup:

| Cache state | Table | `HashMap` | `BTreeMap` |
|---|---|---|---|
| warm | 10.9 | 12.3 | 22.7 |
| table pushed out of L1 | 21.5 | 30.6 | 26.4 |
| table pushed out of L1 and L2 | 35.4 | 38.8 | 34.9 |

The honest reading: the table saves a few nanoseconds of a request that costs about 12 microseconds of CPU.
It stays because it is 102 lines, has a fixed worst case and never allocates.
A `HashMap` would have been fine too. The route table is not where a router wins or loses.

### Upstream connections: a private stack per worker and backend

Each worker keeps its idle keep-alive connections to a backend in a `Vec` and takes the newest one.
The connection used a moment ago has warm kernel socket state and warm buffers.
The ones at the bottom stay unused until the backend closes them.

A request is retried in one case only: the connection came from the stack, the backend had already closed it and no byte of the request was written.
hyper hands the request back in exactly this case.
Nothing else is retried, because the router cannot know whether a `sendTransaction` reached the node.

### Timeouts

Every request has its own timers: one for the answer of the backend, and one inside hyper for the next request head of a client connection.
Arming and disarming them takes about 1% of the CPU time of a request, which is more than the routing itself.
One sweep per second over the open connections would be cheaper. The per-request timers stay because they are two lines of code and exact.

### The response is streamed

[`Relay`](../services/router/src/app/upstream.rs) wraps the body that comes from the backend.
Each frame goes to the client when it arrives.
When the stream ends, the upstream connection goes back to the stack.
A 100 MB answer needs a few socket buffers of memory in the router, not 100 MB.

With 1 MiB responses the profile is 95% kernel time: one copy in and one copy out.
The router itself copies nothing.

### Compression

JSON-RPC answers are text with repeated key names and long base58 and base64 strings.
A `getBlock` answer of mainnet with 1.44 MB of JSON shrinks about 2.9 times with gzip and 5.5 times with zstd at their fastest levels.

The router meets compression in three places.

**An answer that the backend compressed is passed on untouched.**
The `Accept-Encoding` of the client goes to the backend. If the answer comes back with a `Content-Encoding`, the router relays the bytes as they are. It never decompresses an answer and compresses it again.

**An answer that comes back plain is compressed while it is streamed.**
This happens when the client accepts `zstd` or `gzip` and the answer is 1 KiB or larger, or of unknown length. A smaller answer fits into one TCP segment either way.
`zstd` wins when the client accepts both. A coding that the client lists with `q=0` is not used.
The answer then carries `Content-Encoding` and `Vary: accept-encoding` and is sent chunked, because its size is not known when the headers leave.

**A compressed request body is decompressed for routing.**
A body with `Content-Encoding: gzip` or `zstd` is decompressed to find the method.
The output is cut off at 1 MiB plus one byte and such a request gets `413`, so a small body cannot unfold into gigabytes of memory.
The backend receives the plain body and does not have to support compressed requests.

Setting `compress: false` turns off the second place only.

#### Which level

Ratio and speed on that `getBlock` answer, on one core, with the crates the router uses: `flate2` with the `zlib-rs` backend, and `zstd`.

| Level | gzip ratio | gzip MB/s | zstd ratio | zstd MB/s |
|---|---|---|---|---|
| 1 | 2.90 | 364 | 5.50 | 1092 |
| 2 | 3.61 | 230 | 5.95 | 904 |
| 3 | 3.79 | 179 | 6.05 | 790 |
| 4 | 3.87 | 170 | 6.04 | 699 |
| 5 | 3.96 | 142 | 6.21 | 301 |
| 6 | 3.99 | 133 | 6.32 | 264 |

zstd at level 1 compresses better than gzip at level 6 and is 8 times faster.

- Streamed answers use level 1 for both codings. This work runs on the worker thread, and every microsecond there delays the other connections of that worker.
- Stored `getBlock` answers of the head cache use gzip level 6 and zstd level 3. They are compressed once on the encoder pool and reused.

Small answers compress worse. Ratios at level 1 for `getTransaction`-shaped answers cut out of the same block:

| Answer | gzip | zstd |
|---|---|---|
| `getTransaction`, 2.0 KB | 1.37 | 1.66 |
| `getTransaction`, 6.9 KB | 2.45 | 3.01 |
| `getTransaction`, 8.1 KB | 1.91 | 2.37 |
| `getTransaction`, 24.6 KB | 2.90 | 3.66 |

#### One slow answer must not stop the worker

A worker is one thread. While it compresses, no other connection of that worker moves.
One megabyte of JSON takes about 3 ms with gzip and about 1 ms with zstd.
With four clients downloading compressed 1 MiB answers and four clients sending small requests to the same worker, the median latency of the small requests rose from 48 µs to 10.9 ms.

Two ways out were considered.

- Send the compression to a thread pool, as the head cache does with JSON encoding. Every piece of the answer then travels to another core and back, and each trip costs a wake-up between threads. For the common answer of a few kilobytes that is a lot of machinery around 13 µs of work, which is what zstd needs for 8 KB. This was not built and not measured.
- Compress in steps on the worker and let other connections run between the steps. This was built.

The answer is compressed 8 KiB of input at a time (`COMPRESS_STEP_BYTES`).
After a step, if at least one more full step of input is waiting, the body gives the thread back to the scheduler and goes on in its next turn.
An answer smaller than two steps is compressed in one go.

Two details decide whether this works.

1. Waking itself is not enough. The single-thread scheduler of tokio looks at the sockets only when no task is ready, or after 61 task polls. A task that wakes itself at once keeps the queue full, so the sockets of the other connections are not read. `tokio::task::yield_now` puts the wake-up aside until the scheduler has looked at the sockets once. The first version used a plain self-wake and changed nothing.
2. hyper polls the body a second time after a write. So one turn of a connection compresses two steps, not one.

Small requests on a worker that also serves four compressed 1 MiB downloads:

| 1 MiB answers | Step | 1 MiB answers per second | Small requests per second | Small p50 | Small p99 | Small p99.9 |
|---|---|---|---|---|---|---|
| gzip | no steps | 300 | 390 | 10.94 ms | 19.89 ms | 23.81 ms |
| gzip | 4 KiB | 250 | 8,290 | 472 µs | 736 µs | 1.04 ms |
| gzip | 8 KiB | 260 | 4,448 | 885 µs | 1.40 ms | 1.91 ms |
| gzip | 16 KiB | 280 | 2,518 | 1.60 ms | 2.40 ms | 2.88 ms |
| zstd | no steps | 773 | 953 | 4.66 ms | 7.77 ms | 9.39 ms |
| zstd | 4 KiB | 568 | 14,380 | 230 µs | 826 µs | 1.17 ms |
| zstd | 8 KiB | 602 | 8,389 | 466 µs | 1.11 ms | 1.65 ms |
| zstd | 16 KiB | 678 | 5,617 | 666 µs | 1.33 ms | 1.80 ms |

Each row is the mean of two runs. The rows other than 8 KiB come from builds that differ in that one constant.

8 KiB was chosen. With zstd, the coding the router prefers, small requests then wait as long as they do next to plain 1 MiB downloads: 453 µs at the median.
A step of 4 KiB halves the wait, and the large answers lose about 5% of their rate. It is one constant.
gzip is slower per byte, so the same step holds the worker longer: its rows are about twice the zstd rows.

The compressed bytes are handed to hyper when 16 KiB have gathered or the answer ends (`COMPRESS_FRAME_BYTES`).
An answer of a few kilobytes therefore leaves in one `writev`, the same system calls as a plain answer: 2.00 `writev` per request with zstd, 2.00 plain.
An earlier version yielded after every 8 KiB without looking at what was left. An answer of 8.1 KiB then left in two writes, the headers first, and with zstd the worker served 11% fewer such answers per second.

#### Encoders are reused

A new deflate or zstd encoder allocates its tables and clears them. For an answer of 2 KB that is a third of the whole cost with gzip.
Each worker keeps up to 16 idle encoders of each kind and resets one instead of building it.
Microseconds per answer, a new encoder against a reused one, measured with a throwaway program on the real answers above:

| Answer | gzip, new | gzip, reused | zstd, new | zstd, reused |
|---|---|---|---|---|
| 2.0 KB | 16.1 | 10.8 | 6.9 | 5.8 |
| 6.9 KB | 22.4 | 17.1 | 12.5 | 10.4 |
| 8.1 KB | 30.5 | 24.9 | 15.3 | 13.3 |
| 24.6 KB | 53.4 | 47.5 | 28.0 | 26.4 |

The gzip encoder of `flate2` cannot be reset. So the gzip stream is put together by hand: a fixed 10-byte header, raw deflate, then the CRC-32 and the length. It is a few lines, and it buys the reuse.

When the size of the answer is known, zstd gets it before the first byte (`set_pledged_src_size`). The frame then carries the size, and the encoder picks tables that fit a small answer.

#### A stored block is compressed once, for every client

The head cache keeps a finished `getBlock` answer for reuse. The answer of one request differs from the next only in its last bytes: `,"id":7}`.
So the cache stores the compressed stream of everything before the id and leaves the stream open.
For each request it appends the tail without running an encoder:

- gzip: one last *stored* deflate block with the tail as it is, then the CRC-32 and the length. The CRC of the stored part is kept, and the checksum continues from it over the tail.
- zstd: one last *raw* block, a 3-byte header and the tail.

A compressed `getBlock` answer from memory therefore costs the same on the worker as a plain one: one `writev` of stored bytes, and fewer of them.
Plain, gzip and zstd are three stored answers. The first request for each one starts its encoding and goes to the backend.
A tail longer than 65,535 bytes does not fit into a stored deflate block. Such a request goes to the backend.

`getTransaction` answers are not stored. They come out of the encoder pool plain and go through the streamed compression above.

The Yellowstone stream itself asks the node for zstd (`accept_compressed`). Whether that helps depends on the node: the endpoint used for the measurements sent the stream plain, 1.89 MB per slot on the wire for 1.84 MB kept. So the gain on the stream is not measured here.

### Batches

A batch has to work as if one backend served it.

- All calls belong to one backend, the common case: the original bytes are forwarded.
- Mixed: one smaller batch per backend, sent in parallel, then merged in the order of the request.
- A notification is sent on and gets no answer.
- A backend that answers with anything but an array of the expected length fails the whole batch with `502`. The router never guesses which answer belongs to which call.

The parts of a split batch are requested without `Accept-Encoding`, because the router has to read them. The merged answer is compressed like any other.

### Errors

The router produces HTTP errors only, with an empty body. It never writes a JSON-RPC error.
A client can always tell a failure of the router from an answer of a backend.

### Counters

Each worker has its own block of counters. The block starts on a cache line of its own and only its worker writes to it, with a plain load and store.
`GET /health` sums the blocks.
There is no shared counter, so no cache line travels between cores on the request path.

### Build

| Setting | Effect |
|---|---|
| `lto = "fat"`, `codegen-units = 1` | 6% more requests per second than Cargo's release defaults, 12% fewer user-space instructions per request. |
| `panic = "unwind"` | `panic = "abort"` is 4% faster. Unwinding stays: tokio catches a panic inside the task of one connection, that connection closes and the worker goes on. With `abort` one panic ends the process and every connection of every worker. |
| Profile-guided optimization, `scripts/pgo.sh` | 6% more requests per second, 24% fewer user-space instructions per request. Not the default: the profile has to be recorded again after every change of the code. |
| glibc allocator | mimalloc gave no gain on an earlier revision. The router makes 8 allocations per request, all inside hyper and tokio, so there is little for another allocator to win. |

## Cache efficiency

Hardware counters for one request under the `mix` load:

| Per request | Router, user | Naive, user | Router, kernel | Naive, kernel |
|---|---|---|---|---|
| Instructions | 31,267 | 50,534 | 37,541 | 37,662 |
| Cycles | 17,231 | 26,461 | 29,281 | 29,656 |
| L1 data cache misses | 349 | 557 | 504 | 630 |
| Last-level cache misses | 11.8 | 15.3 | 24.6 | 28.6 |
| Branch misses | 26.5 | 60.4 | 89.4 | 81.1 |

Where the L1 misses of the router's user space come from, by crate: tokio 36%, hyper 22%, the allocator 6%, memcpy 12%, http and httparse 10%, bytes 6%, the router 7%.
The misses left are in the I/O registration of tokio, in moving futures and requests between the two tasks, and in malloc. They belong to the libraries, not to the routing.

What the router does for the caches:

- State is per core. Nothing on the request path is written by two cores.
- Socket events are handled in small batches, so the data of a request is still in L1 when its next step runs.
- The route table answers from one cache line.
- The signature index of the head cache answers from one cache line, also when the signature is unknown.
- Counters of one worker never share a cache line with another worker.
- The newest upstream connection is reused first.
- The request body and the response body are not copied in user space.
- The router's own code allocates nothing on the single-call path.
- An encoder stays with its worker and is reused, so its tables are already in the cache of that core.
- A compressed block answer is stored bytes plus a short tail. No encoder runs when it is served.

## Head cache

The optional head cache answers `getBlock` and `getTransaction` for the newest slots from memory.

```text
Yellowstone gRPC --> ingest --> ring of blocks --+--> getBlock: stored answer, else encode once in the pool
   (control thread)                              |
                            signature index -----+--> getTransaction: encode in the pool
```

**Ingest.** The control thread holds one subscription at `confirmed` with a block filter and a slot filter.
Each block is stored as one byte buffer: every transaction as its own small protobuf message, then a header message.
Decoding the whole buffer gives the block, decoding one range gives one transaction. This uses the merge rule of protobuf and needs no format of its own.
The slot filter tells which slot is finalized.

**Ring.** Blocks sit in an array addressed by `slot % slots`. A new block replaces the one that is `slots` older.

**Signature index.** A lossy hash table. One bucket is one 64-byte cache line with four entries of hash and place.
A new entry replaces the entry of the oldest slot in its bucket.
A wrong or lost entry is harmless: every hit is checked against the real signature after decoding, and a miss goes to the backend.
A lookup costs about 55 ns in a 64 MiB index, hit or miss. This is the price each `getTransaction` pays when the cache is on.

**Encoding.** The stored protobuf is decoded with `solana-storage-proto` and turned into JSON by `solana-transaction-status`, the code an Agave node uses.
The answers therefore have Agave's shape, including `jsonParsed`. A check against mainnet is in benchmarks.md.

**Encoder pool.** Encoding is CPU work, so it never runs on a worker.
A small separate runtime with `threads` threads does it. A request takes a permit first. If none is free, the request goes to the backend.

Measured facts that shaped this part:

- A `getTransaction` answer costs 160 to 440 µs of CPU on average, depending on the transactions asked for. 84% of that is base58 encoding of instruction data inside Agave's encoder. Encoding on the worker thread cut the throughput of that worker to an eighth, so it moved to the pool.
- The first `getBlock` answer for a block costs about 96 ms of CPU as full JSON. A backend answers faster than that. So the first request for a block and a set of options starts the encoding and goes to the backend. Later requests get the stored bytes. No request waits for the encoder.
- A stored `getBlock` answer leaves as the same `Bytes` in one `writev`: 5.7 to 6.6 GiB/s from one worker, plain or compressed. The limit is the kernel copying the bytes, so a smaller answer is a faster one: stored with gzip the worker serves about 5.6 times more answers per second, with zstd about 8 times more.
- Threads started by a pinned worker inherit its CPU mask. The pool is therefore created by the control thread at start.

The rule of the cache is in the README: answer only when certain, never produce an error, send everything else to the backend.

## Tried and dropped

These were measured while the service was being written, on the revision of that moment. They were not repeated on the final code, except where a section above gives a table.

| Idea | Result |
|---|---|
| mimalloc | Under 1% more requests per second on an earlier revision. Removed. |
| "The response leaves in two writes, join them" | Wrong guess. `strace` shows one `writev` per response. |
| Polling epoll after every 8 tasks (`event_interval`) instead of smaller batches | No gain in requests per second, 12% more L1 misses. |
| A smaller read buffer for upstream connections | Slower. |
| `half_close` on client connections | 3.6% fewer instructions per request, but the router can no longer see that a client went away, so a cancelled request would keep its backend busy. |
| Waking the task itself between compression steps | Changed nothing. The scheduler does not look at the sockets while a task is ready. `yield_now` does. |
| One frame to hyper after every compression step | More `writev` calls for the same bytes. The output is now handed over in pieces of 16 KiB. |
| Yielding after every step, also when less than a step is left | An answer just over 8 KiB left in two writes. See [Compression](#compression). |
| Encoding `getTransaction` on the worker thread | 160 to 440 µs per answer block every other connection of that worker. Moved to the pool. |
| The blocking pool of tokio for encoding | Its threads are started by the calling worker and inherit the pin to its core. Replaced by a runtime created at start. |
| Waiting for the encoder in `getBlock` | The first requester waited 96 ms, longer than a backend needs. Now it goes to the backend. |
| One copy of the ring per worker | The lock of the shared ring costs nanoseconds next to an encode. Not built. |
| A wider signature index, 8192 places per slot | The sampled mainnet blocks carried a few hundred transactions. 4096 places keep all of them and use half the memory. |
| Checking the whole JSON-RPC envelope in the cache | Would only change answers to malformed calls. Documented as a limit. |

## How the code is laid out

| File | Lines | What it does |
|---|---|---|
| `main.rs` | 18 | Load the config, start the app. |
| `app/mod.rs` | 125 | Build the table, start one thread per worker, wait for a signal, stop. |
| `app/worker.rs` | 139 | One worker: listener, runtime, accept loop, graceful stop. |
| `app/proxy.rs` | 154 | One request: read, route, forward, relay. |
| `app/upstream.rs` | 168 | Connection stack of one backend, retry rule, `Relay`. |
| `app/compress.rs` | 337 | Codings, the streamed compression in steps, encoder reuse, stored streams with an appended tail. |
| `app/scan.rs` | 143 | The scanner: `method`, members, array elements. |
| `app/table.rs` | 102 | The route table. |
| `app/batch.rs` | 139 | Split a batch, merge the answers. |
| `app/methods.rs` | 107 | The three method lists. |
| `app/stats.rs` | 71 | Counters and the `/health` text. |
| `app/config.rs`, `constants.rs`, `types.rs` | 144 | Config file, tuning constants, `Backend` and `Route`. |
| `app/head/*` | 602 | Head cache: ingest, ring, index, answers. Compiled only with the `head` feature. |

Conventions:

- No comments in the code. Names and these documents explain it.
- No `unwrap`, `expect` or `panic!` in the service. Errors carry a context and go up.
- Numbers that tune behaviour live in `constants.rs`. Sizes come from `size_of`, not from literals.
- The code is formatted by `cargo fmt` with its default settings.
- The service has no test suite of its own. Its behaviour is checked from outside by `services/bench`: 84 cases against mock backends before every benchmark run, and self-checks at the start of the micro benchmark.

## Limits and next steps

- HTTP/1.1 only, no TLS, no WebSocket.
- No health-based choice between several nodes of one kind. One address per backend.
- Large responses are bound by kernel copies. `splice` or io_uring could remove one copy. Neither was tried.
- Compression: gzip and zstd only, no brotli. The `q` weights of `Accept-Encoding` are read only to see a refusal. `Cache-Control: no-transform` is not checked. Trailers of a backend answer are dropped when the router compresses it.
- Head cache: encode popular `getBlock` shapes when a block arrives, as Superbank can; support Superbank's `footer` option; pin the encoder threads; a faster base58 would cut the cost of a `getTransaction` answer several times.
