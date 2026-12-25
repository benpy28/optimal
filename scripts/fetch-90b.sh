#!/usr/bin/env bash
# Fetches and builds NIST's own implementation of the entropy estimators of
# SP 800-90B (public domain), a test tool only: fetch-90b.sh <folder>. Pinned
# by commit. Needs libbz2-dev libdivsufsort-dev libjsoncpp-dev libssl-dev.
set -euo pipefail
out="${1:?folder}"
commit=87c104d0ed4cbc96103e7b8b38d6f2c7e0a6b289
if [ ! -d "$out" ]; then
    mkdir -p "$out"
    git -C "$out" init -q
    git -C "$out" fetch -q --depth 1 https://github.com/usnistgov/SP800-90B_EntropyAssessment.git "$commit"
    git -C "$out" -c advice.detachedHead=false checkout -q FETCH_HEAD
fi
[ "$(git -C "$out" rev-parse HEAD)" = "$commit" ]
[ -z "$(git -C "$out" status --porcelain --untracked-files=no)" ]
make -C "$out/cpp" non_iid >/dev/null
