#!/usr/bin/env python3
import collections
import re
import sys

CRATE = re.compile(
    r"(solana_rpc_router|bench|baseline|hyper_util|hyper|http_body_util|http_body|httparse|http|tokio|mio|bytes|serde_json|serde"
    r"|solana_[a-z_]+|prost|bs58|base64|socket2|logger_base|tracing[a-z_]*|flate2|zlib_rs|crc32fast|zstd_safe|zstd)::"
)
MERGED = {
    "hyper_util": "hyper",
    "http_body_util": "hyper",
    "http_body": "hyper",
    "mio": "tokio",
    "flate2": "compression",
    "zlib_rs": "compression",
    "crc32fast": "compression",
    "zstd_safe": "compression",
    "zstd": "compression",
}
ROUTER = "solana_rpc_router"
ROUTING = ("::scan", "::table")
ALLOCATOR = {
    "malloc",
    "free",
    "calloc",
    "realloc",
    "cfree@GLIBC_2.2.5",
    "__libc_calloc",
    "_int_malloc",
    "_int_free",
    "_int_realloc",
    "_int_free_merge_chunk",
    "_int_free_create_chunk",
    "_int_free_maybe_consolidate.part.0",
    "malloc_consolidate",
    "unlink_chunk.isra.0",
    "sysmalloc",
    "tcache_get",
    "tcache_put",
}
MEMCPY = {
    "__memmove_avx_unaligned_erms",
    "__memcpy_avx_unaligned_erms",
    "__memset_avx2_unaligned_erms",
    "__memcmp_avx2_movbe",
    "__memchr_avx2",
}
ZSTD_LIBRARY = ("ZSTD_", "HUF_", "FSE_", "HIST_")
SYSCALL_ENTRY = "entry_SYSCALL_64"
SYSCALL = "__x64_sys_"
INTERRUPT = "asm_"
SEND = {"writev", "sendto", "write", "sendmsg"}
RECEIVE = {"recvfrom", "read", "readv", "recvmsg"}
WAKE = "try_to_wake_up"
DELIVERY = {
    "tcp_v4_rcv",
    "tcp_rcv_established",
    "net_rx_action",
    "__netif_receive_skb",
    "process_backlog",
    "__do_softirq",
    "handle_softirqs",
    "do_softirq",
    "__local_bh_enable_ip",
}
SHOWN_FROM = 0.001


def kernel(frames):
    call = next((frame.removeprefix(SYSCALL) for frame in frames if frame.startswith(SYSCALL)), "")
    if call in SEND:
        if any(WAKE in frame for frame in frames):
            return "kernel send: wake the peer process"
        if any(frame in DELIVERY for frame in frames):
            return "kernel send: loopback delivery to the peer socket"
        return "kernel send: tcp transmit"
    if call in RECEIVE:
        return "kernel receive"
    if call.startswith("epoll"):
        return "kernel epoll"
    return "kernel other"


def owner(frame):
    if frame in ALLOCATOR:
        return "user allocator"
    if frame in MEMCPY:
        return "user memcpy"
    if frame.startswith(ZSTD_LIBRARY):
        return "user compression"
    found = CRATE.search(frame)
    if not found:
        return None
    crate = found.group(1)
    if crate == ROUTER:
        return "user router: scan + table" if any(part in frame for part in ROUTING) else "user router: the rest"
    return "user " + MERGED.get(crate, crate)


def user(frames):
    return next((group for group in map(owner, reversed(frames)) if group), "user other (libc, vdso, startup)")


def group(frames):
    entry = next((position for position, frame in enumerate(frames) if frame.startswith(SYSCALL_ENTRY)), None)
    if entry is not None:
        return kernel(frames[entry:])
    if any(frame.startswith(INTERRUPT) for frame in frames):
        return "kernel interrupts"
    return user(frames)


def main():
    groups = collections.Counter()
    for line in open(sys.argv[1]):
        stack, samples = line.rsplit(" ", 1)
        groups[group(stack.split(";"))] += int(samples)
    total = sum(groups.values())
    in_kernel = sum(samples for name, samples in groups.items() if name.startswith("kernel"))
    print(f"kernel {100 * in_kernel / total:.1f}%  user {100 * (total - in_kernel) / total:.1f}%")
    for name, samples in groups.most_common():
        if samples / total >= SHOWN_FROM:
            print(f"  {100 * samples / total:5.1f}%  {name}")


main()
