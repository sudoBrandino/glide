"""Time both session roles in memory, including fresh ephemerals, framing and split.

Run python3 tools/bench_xxhfs.py [--samples 200]. No sockets, RTT, pairing or media.
"""
import argparse
import io
import math
import os
from statistics import median
from time import perf_counter_ns

from cryptography.hazmat.primitives.asymmetric.x25519 import X25519PrivateKey

import glide_noise as gn


def handshake(viewer, host, hfs):
    if hfs:
        offer, _ = gn.viewer_offer(viewer)
        selection = gn.host_preamble(gn.HFS_VERSION)
        ini = gn.HandshakeXX(True, viewer, offer + selection, hfs=True)
        extra = gn.fixed_frame(ini.write_message(), gn.HFS_MSG1_LEN)
    else:
        pre = gn.client_preamble()
        ini = gn.HandshakeXX(True, viewer, pre)
        offer = pre + gn.frame(ini.write_message())
        extra = b""

    replies = []
    from_viewer = io.BytesIO(offer + extra)
    res = gn.host_response(host, from_viewer.read(24), from_viewer.read, replies.append,
                           lambda: (gn.ST_OK, 0), os.urandom(32))
    from_host = io.BytesIO(b"".join(replies))
    version = gn.HFS_VERSION if hfs else gn.LEGACY_VERSION
    if from_host.read(8) != gn.host_preamble(version):
        raise ValueError("wrong selection")
    msg2 = gn.read_frame(from_host.read, gn.HFS_MSG2_LEN if hfs else None)
    if gn.parse_msg2_payload(ini.read_message(msg2))[0] != version:
        raise ValueError("wrong version")
    third = gn.frame(ini.write_message(gn.msg3_payload(0, os.urandom(32), "test-viewer")))
    gn.parse_msg3_payload(res.read_message(gn.read_frame(io.BytesIO(third).read)))
    tx, rx = ini.split()
    htx, hrx = res.split()
    if (tx.k, rx.k) != (hrx.k, htx.k) or ini.handshake_hash() != res.handshake_hash():
        raise ValueError("handshake mismatch")
    return len(offer) + len(extra) + sum(map(len, replies)) + len(third)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--samples", type=int, default=200)
    n = parser.parse_args().samples
    if n < 1:
        parser.error("--samples must be positive")
    viewer, host = X25519PrivateKey.generate(), X25519PrivateKey.generate()
    times, sizes = [[], []], [0, 0]
    # Warm up the provider and alternate order on each pair of samples.
    for i in range(-10, n):
        for hfs in ((True, False) if i % 2 else (False, True)):
            start = perf_counter_ns()
            sizes[hfs] = handshake(viewer, host, hfs)
            elapsed = perf_counter_ns() - start
            if i >= 0:
                times[hfs].append(elapsed / 1000)
    print(f"Python, two roles in memory, {n} samples per revision, microseconds")
    for name, values, size in zip(("XX", "XXhfs"), times, sizes):
        p95 = sorted(values)[math.ceil(.95 * n) - 1]
        print(f"{name:5}  median {median(values):.1f}  p95 {p95:.1f}  {size} wire bytes")
    print(f"Wire difference {sizes[1] - sizes[0]:+d} bytes, one additional RTT")


if __name__ == "__main__":
    main()
