#!/usr/bin/env python3
"""Boots an image many times and looks at what differs.

    boots-test.py --boots <n> [--jobs <n>] [--distinct <n>] [--ready-ms <limit>] <iso>

--distinct   fails unless the kernel was at that many different addresses, and
             so was its map of memory (test kernel: build/optimal-ktest-boots.iso)
--ready-ms   fails unless the mean time from the kernel's entry to its `kernel
             ready` line is under the limit, by a one-sided 95% bound. Without
             it the time is only reported: it counts as measured on a machine
             that does nothing else (design/benchmarks.md), one boot at a time.

A boot that doesn't get to `OPTIMAL: kernel booted` fails either way.
"""
import argparse
import math
import os
import re
import statistics
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

# Student's t, one-sided 95%, by degrees of freedom; between two, the lower
# degrees' larger value.
T95 = {1: 6.314, 2: 2.920, 3: 2.353, 4: 2.132, 5: 2.015, 9: 1.833, 14: 1.761, 19: 1.729, 29: 1.699, 59: 1.671, 99: 1.660}


def boot(iso, kvm, folder, i):
    log = Path(folder) / f"{i}.log"
    accel = ["-accel", "kvm", "-cpu", "host"] if kvm else ["-accel", "tcg"]
    qemu = subprocess.Popen(
        ["qemu-system-x86_64", *accel, "-M", "q35", "-m", "512M", "-cdrom", iso, "-display", "none",
         "-serial", f"file:{log}", "-no-reboot"], stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        end = time.monotonic() + 60
        while time.monotonic() < end and qemu.poll() is None:
            text = log.read_text(errors="replace") if log.exists() else ""
            if "OPTIMAL: kernel booted" in text or "OPTIMAL: system halted" in text or "PANIC" in text:
                break
            time.sleep(0.05)
    finally:
        qemu.kill()
        qemu.wait()
    return log.read_text(errors="replace") if log.exists() else ""


def main():
    args = argparse.ArgumentParser()
    args.add_argument("--boots", type=int, required=True)
    args.add_argument("--jobs", type=int, default=1)
    args.add_argument("--distinct", type=int)
    args.add_argument("--ready-ms", type=float)
    args.add_argument("iso")
    args = args.parse_args()
    kvm = os.access("/dev/kvm", os.W_OK)
    with tempfile.TemporaryDirectory() as folder, ThreadPoolExecutor(args.jobs) as pool:
        logs = list(pool.map(lambda i: boot(args.iso, kvm, folder, i), range(args.boots)))
    failures = []
    bad = [log for log in logs if "OPTIMAL: kernel booted" not in log]
    if bad:
        failures.append(f"{len(bad)} of {args.boots} boots did not finish; the first:\n{bad[0][-3000:]}")

    if args.distinct:
        for what in ("kernel", "direct map"):
            seen = {m[1] for log in logs if (m := re.search(rf"^kaslr: .*\b{what} (0x[0-9a-f]+)", log, re.M))}
            print(f"{what}: {len(seen)} different addresses in {args.boots} boots, {args.distinct} wanted")
            if len(seen) < args.distinct:
                failures.append(f"{what}: too few different addresses")

    ready = [float(m[1]) for log in logs if (m := re.search(r"^kernel ready: ([0-9.]+) ms after entry\r?$", log, re.M))]
    if len(ready) != args.boots or len(ready) < 2:
        failures.append(f"only {len(ready)} of {args.boots} boots said when the kernel was ready")
    else:
        mean = statistics.mean(ready)
        t = T95[max(d for d in T95 if d <= len(ready) - 1)]
        bound = mean + t * statistics.stdev(ready) / math.sqrt(len(ready))
        print(f"kernel ready: mean {mean:.1f} ms, at most {bound:.1f} ms with 95% confidence, "
              f"{min(ready):.1f} to {max(ready):.1f} ms, {len(ready)} boots, {'KVM' if kvm else 'TCG'}")
        if args.ready_ms and bound >= args.ready_ms:
            failures.append(f"kernel ready: {bound:.1f} ms is not under {args.ready_ms} ms")
    for failure in failures:
        print(f"FAIL: {failure}")
    sys.exit(1 if failures else 0)


if __name__ == "__main__":
    main()
