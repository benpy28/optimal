#!/usr/bin/env bash
# fetch-microcode.sh <dir>: the vendors' current CPU microcode releases, for
# optimal-ucode's tests (crates/ucode/src/suite/real.rs). Both are
# redistributable binaries, used here as test data and not kept in the
# repository:
#   <dir>/intel/     Intel's update files, one per family-model-stepping
#   <dir>/amd/       AMD's containers
#   <dir>/amd-README what AMD says is in them
# Each release is pinned by commit and every file by SHA-256 (the sums of
# all of them, in name order, are summed again).
set -euo pipefail
INTEL_COMMIT=d71fe4e2f0f70a49ebbac7f2c7e915f181361974   # microcode-20261110
INTEL_SUM=338c36ca0755fae7d735afa9017448d244a26bda277ded8dab86c53c40cde674
AMD_COMMIT=d418cdea2c593f58f08dc0bde55bd87a9418fab6     # 2026-12-10
AMD_SUM=0f0a1b8dbb663a74ff4844d344b6364d780f97b29c475d49079793e55a2e6df6
out="$1"
mkdir -p "$out"
out="$(cd "$out" && pwd)"
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# fetch <url> <commit> <folder>: that folder alone, to $tmp/<folder>. Not
# GitLab's raw file addresses: it answers 429 to a few of those in a row.
fetch() {
    local repo="$tmp/repo-$3"
    git init -q "$repo"
    git -C "$repo" remote add o "$1"
    git -C "$repo" config remote.o.promisor true
    git -C "$repo" config remote.o.partialclonefilter blob:none
    git -C "$repo" fetch -q --depth 1 --filter=blob:none o "$2"
    git -C "$repo" checkout -q FETCH_HEAD -- "$3"
    mv "$repo/$3" "$tmp/$3"
}
fetch https://github.com/intel/Intel-Linux-Processor-Microcode-Data-Files "$INTEL_COMMIT" intel-ucode
fetch https://gitlab.com/kernel-firmware/linux-firmware.git "$AMD_COMMIT" amd-ucode
rm -f "$tmp"/amd-ucode/*.asc

check() {
    local sum
    sum="$(cd "$1" && LC_ALL=C sha256sum -- * | sha256sum | cut -d' ' -f1)"
    [ "$sum" = "$2" ] || { echo "fetch-microcode.sh: $1 has sum $sum, not $2" >&2; exit 1; }
}
check "$tmp/intel-ucode" "$INTEL_SUM"
check "$tmp/amd-ucode" "$AMD_SUM"

rm -rf "$out/intel" "$out/amd" "$out/amd-README"
mv "$tmp/intel-ucode" "$out/intel"
mv "$tmp/amd-ucode/README" "$out/amd-README"
mv "$tmp/amd-ucode" "$out/amd"
echo "microcode: $(ls "$out/intel" | wc -l) Intel files, $(ls "$out/amd" | wc -l) AMD containers in $out"
