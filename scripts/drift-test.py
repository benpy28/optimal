#!/usr/bin/env python3
"""Measures the kernel clock against this host's (kernel/src/drift.rs).

  drift-test.py [--max-ppm P] [--expect-ppm E] [--timeout S] ISO [-- QEMU arguments]
  drift-test.py --self-test

Boots ISO, whose kernel was told `drift=<seconds>`, in QEMU, and notes by
CLOCK_MONOTONIC_RAW, which nothing adjusts, when each clock line's first byte
arrives. Drift is the slope of a least-squares fit of guest time against host
time, less 1. It passes if the slope, with two standard errors added either
way, is within P parts per million of E (0, unless the kernel's clock was made
wrong on purpose).

That says something about the kernel only if the host's clock is good and the
guest runs on time. On a shared cloud machine, whose clock is a guest clock
itself, use a wide limit: it then shows that the exchange works, and no more
(design/scheduler.md, "Time and idle").
"""
import math
import re
import select
import subprocess
import sys
import time

LINE = re.compile(rb"^T (\d+) (\d+)$")


def fit(host, guest):
    """(slope, its standard error, worst residual), times in seconds."""
    n = len(host)
    if n < 3:
        raise ValueError(f"{n} points are too few")
    mean_h, mean_g = math.fsum(host) / n, math.fsum(guest) / n
    h = [x - mean_h for x in host]
    g = [y - mean_g for y in guest]
    spread = math.fsum(x * x for x in h)
    # The slope less 1, fitted by itself, keeps the digits that count.
    error = math.fsum(x * (y - x) for x, y in zip(h, g)) / spread
    rest = [(y - x) - error * x for x, y in zip(h, g)]
    variance = math.fsum(r * r for r in rest) / (n - 2)
    return 1 + error, math.sqrt(variance / spread), max(abs(r) for r in rest)


class Lines:
    """Cuts what arrives into lines, each with when its first byte did."""

    def __init__(self):
        self.partial, self.since = b"", None

    def add(self, data, now):
        out = []
        for piece in data.splitlines(keepends=True):
            if not self.partial:
                self.since = now
            self.partial += piece
            if self.partial.endswith(b"\n"):
                out.append((self.since, self.partial.rstrip(b"\r\n")))
                self.partial = b""
        return out


def judge(points, seconds, max_ppm, expect=0.0):
    """The verdict on [(host ns, number, guest ns)]: (passed, what to say)."""
    if [p[1] for p in points] != list(range(seconds + 1)):
        return False, f"{len(points)} of {seconds + 1} clock lines arrived in order"
    host = [(p[0] - points[0][0]) / 1e9 for p in points]
    guest = [(p[2] - points[0][2]) / 1e9 for p in points]
    if any(b <= a for a, b in zip(guest, guest[1:])):
        return False, "the guest's clock went backwards"
    slope, error, worst = fit(host, guest)
    ppm, two = (slope - 1) * 1e6, 2e6 * error
    text = (
        f"drift {ppm:+.3f} ppm, +/-{two:.3f} (two standard errors), over {seconds} s;"
        f" worst line {worst * 1e6:.0f} us off the fit; limit {expect:g} +/-{max_ppm:g} ppm"
    )
    return abs(ppm - expect) + two <= max_ppm, text


def boot(iso, extra, timeout):
    """Boots it: (points, seconds asked for, the log)."""
    command = ["qemu-system-x86_64", "-m", "512M", "-cdrom", iso, "-boot", "d"]
    command += ["-display", "none", "-no-reboot", "-serial", "stdio", "-monitor", "none", *extra]
    qemu = subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, bufsize=0)
    lines, points, log, seconds = Lines(), [], [], None
    end = time.monotonic() + timeout
    done = False
    try:
        while not done and time.monotonic() < end:
            if not select.select([qemu.stdout], [], [], 1)[0]:
                continue
            data = qemu.stdout.read(65536)
            now = time.clock_gettime_ns(time.CLOCK_MONOTONIC_RAW)
            if not data:
                break
            for at, line in lines.add(data, now):
                log.append(line.decode(errors="replace"))
                if m := LINE.match(line):
                    points.append((at, int(m[1]), int(m[2])))
                elif m := re.match(rb"^drift: (\d+) s, clock ", line):
                    seconds = int(m[1])
                done = done or line == b"drift: done" or b"KERNEL PANIC" in line
    finally:
        qemu.kill()
        qemu.wait()
    return points, seconds, log


def self_test():
    # Two points a side of (0, 0) by hand: y - x is -1, 1, -1, 1 at -3, -1, 1,
    # 3, so the slope less 1 is (3 - 1 - 1 + 3) / 20 = 0.2; the residuals are
    # -0.4, 1.2, -1.2, 0.4, their squares sum to 3.2, and the variance is 1.6.
    slope, error, worst = fit([-3, -1, 1, 3], [-4, 0, 0, 4])
    assert math.isclose(slope, 1.2) and math.isclose(error, math.sqrt(1.6 / 20))
    assert math.isclose(worst, 1.2)

    # 0.7 ppm fast after a day's worth of host time: found to 0.001 ppm.
    base = 86_400 * 10**9
    exact = lambda ppm, n: [(base + k * 10**9, k, 5 + k * 10**9 + k * ppm) for k in range(n)]
    ok, text = judge(exact(700, 601), 600, 1)
    assert ok and text.startswith("drift +0.700 ppm"), text
    assert not judge(exact(1100, 601), 600, 1)[0]
    assert not judge(exact(-1100, 601), 600, 1)[0]
    assert judge(exact(200_300, 601), 600, 1, 200)[0]
    assert not judge(exact(0, 601), 600, 1, 200)[0]
    # The error counts: 0.7 ppm with every other line 1 ms late can't be told
    # from 1 ppm over 10 s.
    late = [(h + k % 2 * 10**6, k, g) for h, k, g in exact(700, 11)]
    assert not judge(late, 10, 1)[0]

    # A line lost, doubled, or a clock that goes back.
    good = exact(0, 11)
    assert judge(good, 10, 1)[0]
    assert not judge(good[:-1], 10, 1)[0]
    assert not judge(good[:5] + good[4:], 10, 1)[0]
    assert not judge(good[:5] + [(good[5][0], 5, 0)] + good[6:], 10, 1)[0]

    # Lines in pieces: each has the time of its first byte.
    lines = Lines()
    assert lines.add(b"T", 10) == []
    assert lines.add(b" 0 5\r", 20) == []
    assert lines.add(b"\nT 1 6\r\nT", 30) == [(10, b"T 0 5"), (30, b"T 1 6")]
    assert lines.add(b" 2 7\r\n", 40) == [(30, b"T 2 7")]
    print("self-test passed")


def main():
    args, extra = sys.argv[1:], []
    if args == ["--self-test"]:
        return self_test()
    if "--" in args:
        at = args.index("--")
        args, extra = args[:at], args[at + 1 :]
    options = {"--max-ppm": 1.0, "--expect-ppm": 0.0, "--timeout": 900.0}
    while len(args) >= 2 and args[0] in options:
        options[args[0]] = float(args[1])
        args = args[2:]
    if len(args) != 1:
        sys.exit(__doc__)
    points, seconds, log = boot(args[0], extra, options["--timeout"])
    passed, text = False, "the kernel never started the exchange"
    if any(w in line for line in log for w in ("KERNEL PANIC", "watchdog: warning")):
        text = "the kernel panicked or changed its clock"
    elif seconds is not None:
        passed, text = judge(points, seconds, options["--max-ppm"], options["--expect-ppm"])
    if not passed:
        print("\n".join(log[-60:]))
    print("\n".join(line for line in log if line.startswith(("time:", "refine:"))))
    print(("PASS: " if passed else "FAIL: ") + text)
    sys.exit(not passed)


if __name__ == "__main__":
    main()
