#!/usr/bin/env bash
# cd-image.sh <esp.img> <optimal-boot-bios ELF> <out.iso>
# A CD that boots on both kinds of firmware: UEFI boots the FAT image, and
# the BIOS stage reads its config and kernel from that same image.
# NO_INFO_TABLE=1 and NO_EFI=1 leave out what the names say, for the tests.
set -euo pipefail
esp=$(realpath "$1"); stages=$(realpath "$2"); out=$(realpath -m "$3")
cd "$(dirname "$0")/.."
cargo build -q --release -p optimal-boot-install
root=$(mktemp -d)
trap 'rm -rf "$root"' EXIT
mkdir "$root/iso"
cp "$esp" "$root/iso/esp.img"
target/release/optimal-boot-install cd-image --image "$stages" --out "$root/iso/bios.img" >/dev/null
bios=(-b bios.img -no-emul-boot -boot-load-size 4)
[ -n "${NO_INFO_TABLE:-}" ] || bios+=(-boot-info-table)
efi=(-eltorito-alt-boot -e esp.img -no-emul-boot -isohybrid-gpt-basdat)
[ -z "${NO_EFI:-}" ] || efi=()
rm -f "$out"
xorriso -as mkisofs -R -J "${bios[@]}" "${efi[@]}" -o "$out" "$root/iso" >"$root/log" 2>&1 || { cat "$root/log"; exit 1; }
