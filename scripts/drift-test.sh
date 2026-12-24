#!/usr/bin/env bash
# The clock-drift exchange on whatever machine this is: it has to work, and
# to tell a right clock from one made 200 ppm fast. This says nothing about
# how good the kernel's clock is: a shared runner's own clock is not good
# enough for that. The measurement (1 ppm over 10 minutes) is
#   scripts/drift-test.py build/optimal-drift.iso -- -machine q35 -accel kvm
#       -cpu host,level=0x15,tsc-frequency=<Hz>
# on a machine that does nothing else, and once more with level=0x14
# (design/scheduler.md, "Time and idle").
set -uo pipefail
cd "$(dirname "$0")/.."
mkdir -p build/test-logs
scripts/drift-test.py --self-test || exit 1

fast=(-accel tcg)
[ -w /dev/kvm ] && fast=(-accel kvm -cpu host)
scripts/drift-test.py --max-ppm 90 --timeout 150 build/optimal-drift-short.iso \
    -- -machine q35 "${fast[@]}" > build/test-logs/drift.log 2>&1 &
right=$!
# Test code fakes the fault, on a TSC that TCG emulates.
scripts/drift-test.py --max-ppm 90 --expect-ppm 200 --timeout 240 build/optimal-ktest-drift-fast.iso \
    -- -machine q35 -accel tcg -cpu max > build/test-logs/drift-fast.log 2>&1 &
wrong=$!
code=0
wait "$right" || code=1
wait "$wrong" || code=1
tail -n 4 build/test-logs/drift.log build/test-logs/drift-fast.log
exit "$code"
