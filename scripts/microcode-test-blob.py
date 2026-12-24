#!/usr/bin/env python3
"""microcode-test-blob.py <dir>: made-up CPU microcode for the boot tests.

good.bin  updates for a Haswell (06-3C-03), revisions 27h and 28h, one for
          another CPU, then an AMD container for an EPYC Rome (17h-31h-0):
          level 830107Ch for any CPU, level 8301090h for one already on
          8301080h
cut.bin   the same, cut in the middle of the last AMD patch

The formats are described in crates/ucode. No CPU would run these: the data
is not signed by anyone.
"""
import os
import struct
import sys


def intel(revision, signature, flags, data_size):
    data = bytes(i * 7 & 0xFF for i in range(data_size))
    total = 48 + data_size
    assert total % 1024 == 0
    header = [1, revision, 0x12242026, signature, 0, 1, flags, data_size, total, 0, 0, 0]
    words = struct.unpack(f"<{data_size // 4}I", data)
    header[4] = -(sum(header) + sum(words)) & 0xFFFFFFFF
    return struct.pack("<12I", *header) + data


def patch(level, patch_id, base, size):
    header = struct.pack("<IIIIIIII32x", 0x12242026, level, 0x8004, base, 0, 0, patch_id, 0)
    assert len(header) == 64
    body = header + bytes(i * 5 & 0xFF for i in range(size - 64))
    return struct.pack("<II", 1, size) + body


def container(pairs, patches):
    table = b"".join(struct.pack("<IIIHH", sig, 0, 0, i, 0) for sig, i in pairs + [(0, 0)])
    return b"DMA\0" + struct.pack("<II", 0, len(table)) + table + b"".join(patches)


good = (
    intel(0x27, 0x306C3, 0x32 | 1, 2000)
    + intel(0x28, 0x306C3, 0x32 | 1, 6096)
    + intel(0x99, 0x40651, 0x72, 976)
    + container(
        [(0x830F10, 0x8310)],
        [patch(0x0830107C, 0x8310, 0, 3200), patch(0x08301090, 0x8310, 0x08301080, 3200)],
    )
)
out = sys.argv[1]
os.makedirs(out, exist_ok=True)
for name, blob in [("good.bin", good), ("cut.bin", good[:-1000])]:
    with open(os.path.join(out, name), "wb") as f:
        f.write(blob)
