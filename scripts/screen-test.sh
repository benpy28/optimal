#!/usr/bin/env bash
# What the screen shows, against the serial port (scripts/screen-test.py):
# boot logs and crash reports, on BIOS and UEFI, from 640x480 to 4K, in 16,
# 24 and 32 bits a pixel, with the framebuffer in a graphics card or in RAM,
# and with none.
set -uo pipefail
cd "$(dirname "$0")/.."
source scripts/qemu.sh
LOGDIR=build/screen-logs
mkdir -p "$LOGDIR"
JOBS="${JOBS:-2}"
running=0
names=()

# screen <name> <arguments of screen-test.py>
screen() {
    local name="$1"
    shift
    names+=("$name")
    if [ "$running" -ge "$JOBS" ]; then wait -n; running=$((running - 1)); fi
    rm -f "$LOGDIR/$name.ok"
    { scripts/screen-test.py --save "$LOGDIR/$name.ppm" "$@" >"$LOGDIR/$name.log" 2>&1 && touch "$LOGDIR/$name.ok"; } &
    running=$((running + 1))
}

# A graphics card with room for 4K, whose monitor asks for <width> <height>.
card() { CARD=(-vga none -device "VGA,vgamem_mb=64,xres=$1,yres=$2"); }

screen bios build/optimal.iso
screen bios-16-bit build/optimal-1024x768x16.iso --bits 5,6,5 --size 1024x768
screen bios-24-bit build/optimal-1024x768x24.iso --size 1024x768
screen bios-640x480 build/optimal-640x480x32.iso --size 640x480
# The log of a small screen has scrolled; the report covers its top, or all.
screen bios-crash build/crash-divide.iso --crash
screen bios-crash-640x480 build/optimal-640x480x32-divide.iso --crash --size 640x480
screen bios-panic build/crash-panic.iso --crash
screen bios-double-fault build/crash-double_fault.iso --crash
screen bios-stack-overflow build/crash-stack_overflow.iso --crash
screen bios-long-report build/crash-long_report.iso --crash
screen bios-early-panic build/crash-early_panic.iso --crash --early
screen bios-headless build/optimal.iso --headless -- -vga none
if [ -n "$OVMF" ]; then
    screen uefi build/optimal.iso --ovmf "$OVMF"
    card 1920 1080
    screen uefi-1080p build/optimal.iso --ovmf "$OVMF" --size 1920x1080 -- "${CARD[@]}"
    card 2560 1440
    screen uefi-1440p build/optimal.iso --ovmf "$OVMF" --size 2560x1440 -- "${CARD[@]}"
    card 3840 2160
    screen uefi-4k build/optimal-3840x2160x32.iso --ovmf "$OVMF" --size 3840x2160 -- "${CARD[@]}"
    screen uefi-4k-crash build/optimal-3840x2160x32-divide.iso --crash --ovmf "$OVMF" --size 3840x2160 -- "${CARD[@]}"
    screen uefi-in-ram build/optimal.iso --ovmf "$OVMF" -- -vga none -device ramfb
    screen uefi-early-panic build/crash-early_panic.iso --crash --early --ovmf "$OVMF"
fi
wait

fail=0
for name in "${names[@]}"; do
    if [ -f "$LOGDIR/$name.ok" ]; then
        echo "PASS: $name ($(tail -n 1 "$LOGDIR/$name.log"))"
        rm -f "$LOGDIR/$name."*
    else
        fail=$((fail + 1))
        echo "FAIL: $name"
        cat "$LOGDIR/$name.log"
    fi
done
echo "===== screens: $((${#names[@]} - fail)) passed, $fail failed ====="
[ "$fail" -eq 0 ]
