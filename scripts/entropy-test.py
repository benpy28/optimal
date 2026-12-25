#!/usr/bin/env python3
"""Tests the randomness the kernel places itself with (design/boot.md, KASLR).

    entropy-test.py <ea_non_iid> [<guest log>...]

<ea_non_iid> is NIST's own implementation of SP 800-90B, section 6.3
(scripts/fetch-90b.sh). Each log is of build/optimal-ktest-jitter.iso.

- Timing samples, 10^6 from this machine and 10^6 from each guest: the 90B
  estimate has to be at least what the kernel credits, 1/8 bit a sample.
- Places for the kernel, 10^6, each from a pool of its own filled with timing
  alone (RDRAND left out, though the kernel mixes it in): the 90B estimate for
  the most common value at least 9 bits, a chi-square test against all places
  being equally likely, and NIST's whole set of estimators on the place's low
  two bytes, which take symbols of at most 8 bits.
"""
import math
import re
import struct
import subprocess
import sys
import tempfile
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
N = 1_000_000
CREDITED = 1 / 8
# optimal_random::slot::places for the STEPS of examples/host.rs.
STEPS = 2
PLACES = 512 * (512 - STEPS + 1)

failed = False


def check(ok, what):
    global failed
    failed |= not ok
    print(("PASS: " if ok else "FAIL: ") + what, flush=True)


def host(*args):
    subprocess.run(["cargo", "build", "-q", "--release", "--example", "host"], cwd=ROOT / "crates/random", check=True)
    return subprocess.run([ROOT / "crates/random/target/release/examples/host", *args],
                          check=True, stdout=subprocess.PIPE).stdout


def guest(log):
    lines = re.findall(r"^jitter: ([0-9a-f]{128})$", Path(log).read_text(errors="replace"), re.M)
    return bytes.fromhex("".join(lines))[:N]


def estimate(tool, name, samples):
    """NIST's estimate of the min-entropy of one sample, in bits."""
    if len(samples) != N:
        return name, None
    with tempfile.NamedTemporaryFile() as file:
        file.write(samples)
        file.flush()
        out = subprocess.run([tool, "-v", file.name, "8"], check=True, stdout=subprocess.PIPE, text=True).stdout
    # Two figures, or only the first when each byte is taken as one symbol;
    # the last line is the lower of them.
    return name, float(re.findall(r"^(?:min\(.*\)|H_original): ([0-9.]+)$", out, re.M)[-1])


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    tool = sys.argv[1]
    slots = [s for (s,) in struct.iter_unpack("<I", host("slots", str(N)))]
    raw = {"this machine": host("raw", str(N))} | {Path(log).name: guest(log) for log in sys.argv[2:]}
    streams = {name: samples for name, samples in raw.items()}
    streams["low byte"] = bytes(s & 0xFF for s in slots)
    streams["next byte"] = bytes(s >> 8 & 0xFF for s in slots)
    with ThreadPoolExecutor(4) as pool:
        estimates = dict(pool.map(lambda item: estimate(tool, *item), streams.items()))

    for name in raw:
        h = estimates[name]
        check(h is not None and h >= CREDITED,
              f"timing samples of {name}: " + (f"{h:.3f} bits each, {CREDITED} credited" if h is not None
                                               else f"{len(raw[name])} samples instead of {N}"))

    counts = Counter(slots)
    # SP 800-90B, 6.3.1: the upper end of a 99% interval for the commonest.
    p = max(counts.values()) / N
    p = min(1, p + 2.576 * math.sqrt(p * (1 - p) / (N - 1)))
    check(-math.log2(p) >= 9, f"places, most common value: {-math.log2(p):.2f} bits, 9 wanted")
    valid = all(s % 512 + STEPS <= 512 and s < 512 * 512 for s in counts)
    check(valid, f"places: {len(counts)} different ones of {PLACES}, all allowed")
    # Chi-square with this many degrees of freedom is as good as normal. Too
    # even is as wrong as too uneven; 5 deviations are chance once in 1.7 million.
    expected = N / PLACES
    chi2 = sum((c - expected) ** 2 for c in counts.values()) / expected + (PLACES - len(counts)) * expected
    off = (chi2 - (PLACES - 1)) / math.sqrt(2 * (PLACES - 1))
    check(abs(off) < 5, f"places, chi-square: {off:+.2f} standard deviations from equally likely")
    # An ideal source gets a little over 7 bits a byte from these estimators
    # at this many samples.
    for name in ("low byte", "next byte"):
        check(estimates[name] >= 6.5, f"places, {name}: {estimates[name]:.2f} bits of 8, 6.5 wanted")
    sys.exit(failed)


if __name__ == "__main__":
    main()
