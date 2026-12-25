#!/usr/bin/env bash
# Boots build/optimal-ktest-jitter.iso and keeps the million timing samples it
# writes, for scripts/entropy-test.py: build/test-logs/jitter-tcg.log and,
# where there is KVM, jitter-kvm.log.
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/qemu.sh
mkdir -p build/test-logs
DONE_PATTERN="jitter: done"
modes=(tcg)
[ -w /dev/kvm ] && modes+=(kvm)
for mode in "${modes[@]}"; do
    (
        QEMU_ACCEL=(-accel "$mode")
        [ "$mode" = kvm ] && QEMU_ACCEL+=(-cpu host)
        run_qemu build/optimal-ktest-jitter.iso "build/test-logs/jitter-$mode.log" bios q35 512M 1 240
    ) &
done
wait
