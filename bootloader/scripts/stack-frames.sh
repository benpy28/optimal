#!/usr/bin/env bash
# stack-frames.sh [loader.efi]
# Fails if any function of the loader has a stack frame over 64 KiB, half of
# the 128 KiB UEFI promises an application (UEFI 2.3.4). Nothing else catches
# an overflow on every machine: with 8 CPUs OVMF has a guard page there and
# the boot triple-faults, with fewer the loader writes over other memory.
# The largest frame today is the config parser's, about 53 KiB, which is
# gone once it returns.
set -euo pipefail
cd "$(dirname "$0")/.."
efi=${1:-target/x86_64-unknown-uefi/release/optimal-boot.efi}
objdump -d -M att "$efi" | python3 -I -c '
import re, sys
frames, eax = [], None
for line in sys.stdin:
    if m := re.search(r"sub\s+\$0x([0-9a-f]+),%rsp", line):
        frames.append((int(m[1], 16), line.split(":")[0].strip()))
    # Frames of a page or more go through a stack probe, size in eax.
    elif m := re.search(r"mov\s+\$0x([0-9a-f]+),%eax", line):
        eax = int(m[1], 16)
    elif re.search(r"sub\s+%rax,%rsp", line) and eax:
        frames.append((eax, line.split(":")[0].strip()))
frames.sort(reverse=True)
if len(frames) < 50:
    sys.exit(f"stack frames: only {len(frames)} found; the disassembly is not as expected")
print("largest stack frames:", ", ".join(f"{n} at {a}" for n, a in frames[:4]))
if frames[0][0] > 64 * 1024:
    sys.exit("stack frames: over 64 KiB; put large values on the heap")
'
