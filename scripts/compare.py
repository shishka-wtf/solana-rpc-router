#!/usr/bin/env python3
import gzip
import json
import os
import subprocess
import sys
import time
import urllib.error
import urllib.request

ROUTER = os.environ.get("ROUTER", "http://127.0.0.1:8899")
REFERENCE = os.environ["REFERENCE"]
BLOCKS = int(os.environ.get("BLOCKS", 2))
TRANSACTIONS = int(os.environ.get("TRANSACTIONS", 6))
BEHIND = int(os.environ.get("BEHIND", 20))
VERSION = int(os.environ.get("VERSION", 1))
IGNORE = os.environ.get("IGNORE", "").split(",")
CODINGS = os.environ.get("CODINGS", "identity,gzip,zstd").split(",")
COMPRESS_MIN_BYTES = 1024
RETRIES = 8
PAUSE = 5
ENCODING = 0.3
BASE = {"commitment": "confirmed", "maxSupportedTransactionVersion": VERSION}
LISTED = {"transactionDetails": "signatures", "rewards": False}
BLOCK_SHAPES = [
    {},
    {"commitment": "finalized"},
    {"encoding": "base64"},
    {"encoding": "jsonParsed"},
    {"transactionDetails": "accounts"},
    {"transactionDetails": "none"},
]
TRANSACTION_SHAPES = [{}, {"commitment": "finalized"}, {"encoding": "base64"}, {"encoding": "jsonParsed"}]
HEADERS = {"content-type": "application/json", "user-agent": "solana-rpc-router-compare"}
REFERENCE_HEADERS = HEADERS | dict(header.split(": ", 1) for header in os.environ.get("REFERENCE_HEADER", "").splitlines())
DECODERS = {
    "identity": bytes,
    "gzip": gzip.decompress,
    "zstd": lambda body: subprocess.run(["zstd", "-dc"], input=body, capture_output=True, check=True).stdout,
}
tally = {"same": 0, "DIFF": 0, "skip": 0, "miss": 0}


def call(url, method, params, coding="identity"):
    body = json.dumps({"jsonrpc": "2.0", "id": 1, "method": method, "params": params}).encode()
    headers = (REFERENCE_HEADERS if url == REFERENCE else HEADERS) | {"accept-encoding": coding}
    for _ in range(RETRIES):
        try:
            with urllib.request.urlopen(urllib.request.Request(url, body, headers), timeout=120) as response:
                used = response.headers.get("content-encoding", "identity")
                plain = DECODERS[used](response.read())
                return json.loads(plain), used, len(plain)
        except urllib.error.HTTPError as error:
            if error.code != 429:
                raise
            time.sleep(PAUSE)
    sys.exit(f"{url} keeps answering 429")


def head():
    with urllib.request.urlopen(ROUTER + "/health", timeout=10) as response:
        return json.load(response)["head"]


def trimmed(result):
    return {key: value for key, value in result.items() if key not in IGNORE} if isinstance(result, dict) else result


def difference(left, right, path="result"):
    if isinstance(left, dict) and isinstance(right, dict):
        for key in sorted(left.keys() | right.keys()):
            if key not in left or key not in right:
                return f"{path}.{key} is on one side only"
            found = difference(left[key], right[key], f"{path}.{key}")
            if found:
                return found
        return None
    if isinstance(left, list) and isinstance(right, list):
        if len(left) != len(right):
            return f"{path} has {len(left)} and {len(right)} items"
        for position, pair in enumerate(zip(left, right)):
            found = difference(*pair, f"{path}[{position}]")
            if found:
                return found
        return None
    return None if left == right else f"{path}: {str(left)[:60]} != {str(right)[:60]}"


def compare(method, params):
    label = f"{method} {json.dumps(params)[:100]}"
    expected, _, _ = call(REFERENCE, method, params)
    if expected.get("result") is None:
        tally["skip"] += 1
        print(f"skip {label}: reference says {json.dumps(expected.get('error'))[:120]}")
        return None
    for coding in CODINGS:
        answer = cached(method, params, coding)
        if answer is None:
            tally["miss"] += 1
            print(f"miss {coding} {label}: the router did not answer from the head cache")
            continue
        got, used, size = answer
        found = difference(trimmed(got.get("result")), trimmed(expected["result"]))
        if not found and used != coding and size >= COMPRESS_MIN_BYTES:
            found = f"content-encoding is {used}"
        verdict = "DIFF" if found else "same"
        tally[verdict] += 1
        print(f"{verdict} {coding} {label}{': ' + found if found else ''}")
    return expected["result"]


def cached(method, params, coding):
    for _ in range(RETRIES):
        hits = head()["hits"]
        reply = call(ROUTER, method, params, coding)
        if head()["hits"] > hits:
            return reply
        time.sleep(ENCODING)
    return None


def main():
    for _ in range(BLOCKS):
        slot = head()["slot"] - BEHIND
        listing = compare("getBlock", [slot, BASE | LISTED])
        signatures = listing["signatures"] if listing else []
        for signature in signatures[:: max(1, len(signatures) // TRANSACTIONS)][:TRANSACTIONS]:
            for shape in TRANSACTION_SHAPES:
                compare("getTransaction", [signature, BASE | shape])
        for shape in BLOCK_SHAPES:
            compare("getBlock", [slot, BASE | shape])
    print(f"{tally['same'] + tally['DIFF']} cached answers compared, {tally['DIFF']} differ, {tally['miss']} not cached, {tally['skip']} skipped")
    sys.exit(tally["DIFF"] != 0 or tally["miss"] != 0)


main()
