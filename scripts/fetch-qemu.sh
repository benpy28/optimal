#!/usr/bin/env bash
# Fetches the QEMU the hostile-device tests run on, since the one CI's host
# has (8.2) can't attach a device from another process: QEMU 10.2.1 as Ubuntu
# 26.04 built it, unmodified, used as a tool only. Its packages, checked by
# apt against Ubuntu's archive key, are unpacked into build/qemu-10.2, with
# their own C library; nothing is installed. The release's own pocket never
# changes, so this is always the same build.
#
# Used through build/qemu-10.2/qemu. Needs an Ubuntu or Debian host with
# Ubuntu's archive key. With STRICT=1 (CI) a failure fails the step.
set -euo pipefail
cd "$(dirname "$0")/.."

OUT="$PWD/build/qemu-10.2"
WANT="QEMU emulator version 10.2.1 "
KEY=/usr/share/keyrings/ubuntu-archive-keyring.gpg

fail() {
    echo "WARN: no QEMU 10.2: $1"
    [ "${STRICT:-0}" = 1 ] && exit 1
    exit 0
}

if [ -x "$OUT/qemu" ] && "$OUT/qemu" --version | grep -qF "$WANT"; then
    exit 0
fi
[ -f "$KEY" ] || fail "no $KEY"

mkdir -p "$OUT/apt/lists/partial" "$OUT/apt/cache/archives/partial" "$OUT/root"
echo "deb [signed-by=$KEY] http://archive.ubuntu.com/ubuntu resolute main universe" >"$OUT/apt/sources.list"
: >"$OUT/apt/status"
options=(-o "Dir::Etc::sourcelist=$OUT/apt/sources.list" -o Dir::Etc::sourceparts=-
    -o "Dir::State=$OUT/apt" -o "Dir::State::status=$OUT/apt/status"
    -o "Dir::Cache=$OUT/apt/cache" -o Debug::NoLocking=1
    -o APT::Install-Recommends=false -o APT::Architecture=amd64
    -o Acquire::Retries=3 -o APT::Sandbox::User="$(id -un)")
apt-get "${options[@]}" -qq update || fail "apt-get update"
apt-get "${options[@]}" -qq -y --download-only install qemu-system-x86 >/dev/null || fail "download"
for package in "$OUT"/apt/cache/archives/*.deb; do
    dpkg-deb -x "$package" "$OUT/root" || fail "$package"
done

# Without "-audio none" it looks for sound modules, finds those of the host's
# own QEMU, and stops because they are of another build.
cat >"$OUT/qemu" <<'WRAPPER'
#!/bin/sh
root="$(dirname "$(readlink -f "$0")")/root"
lib="$root/usr/lib/x86_64-linux-gnu"
QEMU_MODULE_DIR="$lib/qemu"
export QEMU_MODULE_DIR
exec "$lib/ld-linux-x86-64.so.2" --library-path "$lib" "$root/usr/bin/qemu-system-x86_64" \
    -L "$root/usr/share/qemu" -L "$root/usr/share/seabios" -audio none "$@"
WRAPPER
chmod +x "$OUT/qemu"
"$OUT/qemu" --version | grep -F "$WANT" || fail "it does not run"
