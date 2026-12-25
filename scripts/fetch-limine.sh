#!/usr/bin/env bash
# Fetches one release of Limine (BSD-2-Clause bootloader) as built by its
# authors: fetch-limine.sh <version> <folder>. The release is pinned by commit
# and every file in it by SHA-256 (scripts/limine-<version>.sha256), checked
# on every call, before anything of it is run. A folder that already holds the
# release is left as it is; tools built in it (make) are not checked.
set -euo pipefail
version="${1:?version}" out="${2:?folder}"
sums="$(realpath "$(dirname "$0")")/limine-$version.sha256"

case "$version" in
9.6.7) commit=ee5d29cd0a8034612dcd1df3f00052480db785c5 ;;
11.4.1) commit=5be26a73d7b7b4d4477d18be94e1d16e615adf56 ;;
*) echo "fetch-limine: no pin for version $version" >&2; exit 1 ;;
esac

if [ ! -d "$out" ]; then
    mkdir -p "$out"
    git -C "$out" init -q
    git -C "$out" fetch -q --depth 1 https://github.com/limine-bootloader/limine.git "$commit"
    git -C "$out" -c advice.detachedHead=false checkout -q FETCH_HEAD
fi
(cd "$out" && sha256sum --check --strict --quiet "$sums") || {
    echo "fetch-limine: $out is not Limine $version as pinned" >&2
    exit 1
}
