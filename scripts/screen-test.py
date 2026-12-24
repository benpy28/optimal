#!/usr/bin/env python3
"""Does the screen show what the kernel said? (Phase 1d)

Boots an image in QEMU, takes a picture of the screen once the kernel is done,
reads the text in it with the kernel's own font (crates/console/src/font.txt)
and compares all of it with what arrived over the serial port: the end of the
boot log, wrapped to the screen's columns, or a crash report at the top of the
screen and the log below it.

Usage: screen-test.py [options] <iso> [-- extra QEMU arguments]
"""

import argparse
import os
import re
import socket
import subprocess
import sys
import tempfile
import time

ROOT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")

# Text and background, as in kernel/src/console.rs.
LOG = ((0xD6, 0xDE, 0xEB), (0x0B, 0x16, 0x26))
CRASH = ((0xFF, 0xFF, 0xFF), (0x7A, 0x10, 0x20))
MORE = "... the rest is on the serial port only"

BOOTED = "OPTIMAL: kernel booted"
# (crashtest=long_report starts its report with a line of its own.)
CRASHED = re.compile(r"^(?:OPTIMAL: (EXCEPTION|KERNEL PANIC)|report line 1$)", re.M)
UNKNOWN = "\ufffd"


def font():
    """The glyphs' rows as 8-bit numbers, and the character of each."""
    glyphs, name, rows = {bytes(16): " "}, None, []

    def done():
        if name is not None:
            cell = [0, 0] + rows + [0] * (14 - len(rows))
            glyphs[bytes(cell)] = name if len(name) == 1 else UNKNOWN

    with open(os.path.join(ROOT, "crates/console/src/font.txt")) as f:
        for line in f.read().split("\n"):
            if line.startswith("= "):
                done()
                name, rows = line[2:], []
            elif name is not None and line:
                rows.append(sum(0x40 >> x for x, p in enumerate(line) if p == "#"))
    done()
    assert len(glyphs) == 96, f"{len(glyphs)} glyphs"
    return glyphs


GLYPHS = font()


class Picture:
    def __init__(self, ppm):
        magic, size, most, self.pixels = ppm.split(b"\n", 3)
        assert magic == b"P6" and most == b"255"
        self.width, self.height = map(int, size.split())
        # The rules of crates/console/src/paint.rs.
        s = max(1, min(8, self.width // 800, self.height // 720))
        self.scale = s
        self.columns, self.rows = self.width // (8 * s), self.height // (16 * s)
        self.left = (self.width - self.columns * 8 * s) // 2
        self.top = (self.height - self.rows * 16 * s) // 2

    def line(self, row, colours, bits):
        """The text of a row in `colours`, or None if it is not all in them."""
        text, background = (bytes(shade(c, b) for c, b in zip(k, bits)) for k in colours)
        s = self.scale
        cells = [bytearray(16) for _ in range(self.columns)]
        for y in range(16 * s):
            start = ((self.top + row * 16 * s + y) * self.width + self.left) * 3
            line = self.pixels[start : start + self.columns * 8 * s * 3]
            if y % s:
                # Every line of a big pixel is the same.
                if line != before:
                    return None
                continue
            before = line
            if line == background * (self.columns * 8 * s):
                continue
            for x in range(self.columns * 8):
                pixel = line[x * s * 3 : (x + 1) * s * 3]
                if pixel == text * s:
                    cells[x // 8][y // s] |= 0x80 >> (x % 8)
                elif pixel != background * s:
                    return None
        got = [GLYPHS.get(bytes(c)) for c in cells]
        return None if None in got else "".join(got).rstrip(" ")


def shade(value, bits):
    """An 8-bit colour cut to `bits` and shown again by QEMU, which repeats
    the bits it has to fill up the 8."""
    v = value >> (8 - bits)
    return (v << (8 - bits) | v >> (2 * bits - 8)) & 0xFF


def page(text, columns):
    """The rows that `text` takes on a screen that never ends."""
    rows = []
    for line in text.split("\n"):
        line = "".join(c if " " <= c <= "~" else UNKNOWN for c in line.expandtabs(8))
        cut = [line[i : i + columns] for i in range(0, len(line), columns)] or [""]
        rows += [c.rstrip(" ") for c in cut]
    if rows[-1] == "":
        rows.pop()  # Nothing on it yet, so no row.
    return rows


def kernel_text(path):
    with open(path, "rb") as f:
        text = f.read().decode("utf-8", "replace").replace("\r", "")
    at = text.find("Optimal kernel ")
    return "" if at < 0 else text[at:]


def compare(picture, text, bits, early):
    """What is wrong with the picture, as a list of complaints."""
    crash = CRASHED.search(text)
    log = text[: crash.start()] if crash else text
    # On the serial port a report starts on a new line; the log has none.
    if crash and crash.group(1) == "EXCEPTION":
        log = log[:-1]
    want = [(row, LOG) for row in page(log, picture.columns)]
    # It scrolls by a quarter of the screen (crates/console/src/log.rs).
    while len(want) > picture.rows:
        del want[: picture.rows // 4]
    if early:
        want = []  # The log never got on the screen.
    want += [("", LOG)] * (picture.rows - len(want))
    if crash:
        report = page(text[crash.start() :], picture.columns)
        if len(report) > picture.rows:
            report = report[: picture.rows - 1] + [MORE]
        want[: len(report)] = [(row, CRASH) for row in report]
        if early:
            want = want[: len(report)]
    wrong = []
    for n, (row, colours) in enumerate(want):
        got = picture.line(n, colours, bits)
        if got != row:
            wrong.append(f"row {n}: {row!r} expected, {got!r} on the screen")
    return wrong


def monitor(path, command):
    s = socket.socket(socket.AF_UNIX)
    s.connect(path)
    s.settimeout(30)

    def prompt():
        out = b""
        while not out.endswith(b"(qemu) "):
            out += s.recv(65536)

    prompt()
    s.sendall(command.encode() + b"\n")
    prompt()
    s.close()


def main():
    ap = argparse.ArgumentParser(usage="%(prog)s [options] iso [-- extra QEMU arguments]")
    ap.add_argument("iso")
    ap.add_argument("--ovmf", help="boot with this UEFI firmware")
    ap.add_argument("--bits", default="8,8,8", help="bits of red, green and blue")
    ap.add_argument("--size", help="the size the screen must have, as in 640x480")
    ap.add_argument("--crash", action="store_true", help="the kernel must crash")
    ap.add_argument("--early", action="store_true", help="... before its log is on the screen")
    ap.add_argument("--headless", action="store_true", help="the kernel must find no screen")
    ap.add_argument("--timeout", type=float, default=90)
    ap.add_argument("--save", help="keep the picture here (PPM)")
    # Split by hand: argparse before Python 3.13 refuses arguments after a "--"
    # that options come before.
    args = sys.argv[1:]
    cut = args.index("--") if "--" in args else len(args)
    a = ap.parse_args(args[:cut])
    a.qemu = args[cut + 1 :]

    with tempfile.TemporaryDirectory() as tmp:
        serial, mon, ppm = (os.path.join(tmp, n) for n in ("serial", "monitor", "ppm"))
        accel = ["-accel", "kvm", "-cpu", "host"] if os.access("/dev/kvm", os.W_OK) else []
        firmware = ["-drive", f"if=pflash,format=raw,readonly=on,file={a.ovmf}"] if a.ovmf else []
        qemu = subprocess.Popen(
            ["qemu-system-x86_64", *accel, "-M", "q35", "-m", "512M", "-smp", "2"]
            + ["-cdrom", a.iso, "-display", "none", "-no-reboot", *firmware]
            + ["-serial", f"file:{serial}", "-monitor", f"unix:{mon},server,nowait", *a.qemu]
        )
        try:
            finished = "system halted" if a.crash else BOOTED
            end = time.monotonic() + a.timeout
            text = ""
            while not finished + "\n" in text:
                # A panic says nothing at its end; its backtrace is short.
                if "KERNEL PANIC" in text:
                    time.sleep(1)
                    break
                if time.monotonic() > end or qemu.poll() is not None:
                    print(text or "nothing from the kernel")
                    sys.exit("the kernel did not finish")
                time.sleep(0.1)
                text = kernel_text(serial) if os.path.exists(serial) else ""
            if bool(CRASHED.search(kernel_text(serial))) != a.crash:
                sys.exit(f"{text}\nit crashed" if not a.crash else "it did not crash")
            if a.headless:
                if "\nscreen: none (headless)\n" not in text:
                    sys.exit(f"{text}\nit does not say that there is no screen")
                print("OK: no screen, and it says so")
                return
            # The kernel may still print, so the picture has to match what the
            # serial port had just before it, or just after.
            for attempt in range(5):
                time.sleep(0.3)
                before = kernel_text(serial)
                monitor(mon, f"screendump {ppm}")
                with open(ppm, "rb") as f:
                    raw = f.read()
                picture = Picture(raw)
                after = kernel_text(serial)
                bits = [int(b) for b in a.bits.split(",")]
                wrong = compare(picture, after, bits, a.early)
                if not wrong or before == after:
                    break
            if a.save:
                with open(a.save, "wb") as f:
                    f.write(raw)
        finally:
            qemu.kill()
            qemu.wait()

    size = f"{picture.width}x{picture.height}"
    if a.size and size != a.size:
        sys.exit(f"the screen is {size}, not {a.size}")
    if wrong:
        print(after)
        print("\n".join(wrong[:20]))
        sys.exit(f"{len(wrong)} of {picture.rows} rows are wrong")
    print(f"OK: {size}, {picture.columns} columns, {picture.rows} rows as on the serial port")


if __name__ == "__main__":
    main()
