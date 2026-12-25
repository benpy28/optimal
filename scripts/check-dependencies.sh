#!/usr/bin/env bash
# Checks what the kernel, Optimal Boot and their shared crates depend on
# against deny.toml, one lock file at a time. Needs cargo-deny.
#
#   check-dependencies.sh [advisories|bans|licenses|sources ...]   default: all
set -euo pipefail
cd "$(dirname "$0")/.."

failed=0
checked=0
for lock in kernel/Cargo.lock bootloader/Cargo.lock crates/*/Cargo.lock; do
  dir="$(dirname "$lock")"
  echo "== $dir"
  (cd "$dir" && cargo deny --locked check --config "$OLDPWD/deny.toml" "$@") || failed=1
  checked=$((checked + 1))
done
# Every crate of ours has to have been one of them.
for manifest in crates/*/Cargo.toml; do
  if [ ! -e "$(dirname "$manifest")/Cargo.lock" ]; then
    echo "$(dirname "$manifest"): no Cargo.lock, so nothing was checked" >&2
    failed=1
  fi
done
echo "$checked lock files checked"
exit "$failed"
