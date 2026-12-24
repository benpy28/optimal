#!/usr/bin/env bash
# fetch-microcode.sh <dir>: the vendors' current CPU microcode releases, for
# the shipped image (scripts/build-iso.sh) and optimal-ucode's tests
# (crates/ucode/src/suite/real.rs). Both are redistributable binaries, kept
# out of the repository; firmware/microcode/README.md lists them and their
# licences, which must be the ones checked in there.
#   <dir>/microcode.bin  what the image carries: Intel's files (not all: see
#                        below), then AMD's containers, each whole and
#                        unmodified, joined end to end
#   <dir>/intel/         all of Intel's files, one per family-model-stepping
#   <dir>/amd/           AMD's containers
#   <dir>/amd-README     what AMD says is in them
# Each release is pinned by commit and every file by SHA-256 (the sums of
# all of them, in name order, are summed again). A finished <dir> for the
# same pins and script is kept as it is.
set -euo pipefail
INTEL_COMMIT=d71fe4e2f0f70a49ebbac7f2c7e915f181361974   # microcode-20261110
INTEL_SUM=338c36ca0755fae7d735afa9017448d244a26bda277ded8dab86c53c40cde674
AMD_COMMIT=d418cdea2c593f58f08dc0bde55bd87a9418fab6     # 2026-12-10
AMD_SUM=0f0a1b8dbb663a74ff4844d344b6364d780f97b29c475d49079793e55a2e6df6
out="$1"
mkdir -p "$out"
out="$(cd "$out" && pwd)"
# The script too, as it decides what goes into microcode.bin.
stamp="$INTEL_COMMIT $AMD_COMMIT $(sha256sum < "$0")"
licences="$(cd "$(dirname "$0")/../firmware/microcode" && pwd)"
# The finished folder's own sum, so a damaged one is fetched again.
seal() { (cd "$out" && echo "$stamp" && LC_ALL=C sha256sum -- intel/* amd/* amd-README microcode.bin | sha256sum); }
if [ -f "$out/seal" ] && [ "$(seal 2>/dev/null)" = "$(cat "$out/seal")" ]; then
    echo "microcode: already in $out"
    exit 0
fi
tmp="$(mktemp -d)"
trap 'rm -rf "$tmp"' EXIT

# fetch <name> <url> <commit> <licence path> <folder>: that folder and
# licence alone, to $tmp/<name>. Not GitLab's raw file addresses: it answers
# 429 to a few of those in a row.
fetch() {
    local repo="$tmp/$1" try
    git init -q "$repo"
    git -C "$repo" remote add o "$2"
    git -C "$repo" config remote.o.promisor true
    git -C "$repo" config remote.o.partialclonefilter blob:none
    git -C "$repo" config gc.auto 0
    for try in 1 2 3 4 5; do
        if git -C "$repo" fetch -q --depth 1 --filter=blob:none o "$3" &&
            git -C "$repo" checkout -q FETCH_HEAD -- "$4" "$5"; then
            cmp "$repo/$4" "$licences/LICENSE.$1" || {
                echo "fetch-microcode.sh: $1's licence is not the one in firmware/microcode" >&2
                return 1
            }
            return 0
        fi
        echo "fetch-microcode.sh: $1: attempt $try failed" >&2
        sleep $((try * 10))
    done
    return 1
}
fetch intel https://github.com/intel/Intel-Linux-Processor-Microcode-Data-Files "$INTEL_COMMIT" \
    license intel-ucode &
intel_job=$!
fetch amd https://gitlab.com/kernel-firmware/linux-firmware.git "$AMD_COMMIT" \
    LICENSES/LICENSE.amd-ucode amd-ucode
wait "$intel_job"
rm -f "$tmp"/amd/amd-ucode/*.asc

check() {
    local sum
    sum="$(cd "$1" && LC_ALL=C sha256sum -- * | sha256sum | cut -d' ' -f1)"
    [ "$sum" = "$2" ] || { echo "fetch-microcode.sh: $1 has sum $sum, not $2" >&2; exit 1; }
}
check "$tmp/intel/intel-ucode" "$INTEL_SUM"
check "$tmp/amd/amd-ucode" "$AMD_SUM"

rm -rf "$out/intel" "$out/amd" "$out/amd-README" "$out/microcode.bin" "$out/seal"
mv "$tmp/intel/intel-ucode" "$out/intel"
mv "$tmp/amd/amd-ucode/README" "$out/amd-README"
mv "$tmp/amd/amd-ucode" "$out/amd"

# Intel first: after an AMD container an Intel update can't be told from a
# patch (crates/ucode/src/blob.rs). Family 6 CPUs below model 0Fh have no
# 64-bit mode, so their files (06-00 to 06-0e) are left out. So are those of
# the Xeons from Ice Lake on (12 MB of the 19), because Limine on UEFI sets
# 64 MiB aside for the firmware, and on a PC with 128 MiB it then stops with
# "out of memory" on a module somewhere between 7.0 and 7.8 MB. A file with
# the same bytes as an earlier one goes in once: an update names every CPU it
# is for.
(
    export LC_ALL=C
    cd "$out"
    declare -A have
    for f in intel/*; do
        case "$f" in
            intel/06-0[0-9a-e]-*) continue ;;
            intel/06-6[ac]-* | intel/06-8f-* | intel/06-cf-* | intel/06-a[def]-* | intel/06-dd-*) continue ;;
        esac
        sum="$(sha256sum < "$f")"
        [ -z "${have[$sum]:-}" ] || continue
        have[$sum]=1
        cat "$f"
    done
    cat amd/*
) > "$out/microcode.bin"
seal > "$out/seal"
echo "microcode: $(ls "$out/intel" | wc -l) Intel files, $(ls "$out/amd" | wc -l) AMD containers, $(stat -c %s "$out/microcode.bin") bytes for the image in $out"
