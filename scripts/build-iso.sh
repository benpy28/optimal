#!/usr/bin/env bash
# Builds every bootable image CI tests (UEFI + BIOS hybrid ISOs):
#   build/optimal.iso            the normal kernel
#   build/optimal-ktest.iso      kernel with the in-kernel test suite
#   build/crash-<name>.iso       normal kernel told to crash on purpose
# CI runs this; you never need to run it by hand.
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/crashtests.sh

BUILD=build
TARGET=kernel/target/x86_64-unknown-none/release/optimal-kernel

scripts/fetch-limine.sh 9.6.7 "$BUILD/limine"
make -C "$BUILD/limine" >/dev/null

# The CPU vendors' microcode, which the shipped image carries.
VENDOR_UCODE="$BUILD/microcode-vendor"
scripts/fetch-microcode.sh "$VENDOR_UCODE"

# make_iso <kernel ELF> <output ISO> [kernel command line [microcode blob...]]
# Each blob becomes a module with the string "microcode", its hash pinned in
# limine.conf (the kernel refuses more than one).
# TIMEOUT, if set, is how many seconds the menu waits.
# RESOLUTION, if set, is the screen mode to ask Limine for (as in 1024x768x24).
make_iso() {
    local kernel="$1" out="$2" cmdline="${3:-}"
    shift 2; [ "$#" -gt 0 ] && shift
    local root
    root="$(mktemp -d "$BUILD/iso_root.XXXXXX")"
    mkdir -p "$root/boot/limine" "$root/EFI/BOOT"
    # Without the debug sections: Limine reads the whole file into memory, and
    # with them (nine tenths of it) a UEFI PC with 128 MiB ran out. They stay
    # in build/ for debugging.
    objcopy --strip-debug "$kernel" "$root/boot/optimal-kernel"
    local hash
    hash="$(b2sum "$root/boot/optimal-kernel" | cut -d' ' -f1)"
    sed "s|^\(    kernel_path:.*\)$|\1#${hash}\n    cmdline: ${cmdline}|" boot/limine.conf > "$root/boot/limine/limine.conf"
    if [ -n "${TIMEOUT:-}" ]; then
        sed -i "s/^timeout: .*/timeout: $TIMEOUT/" "$root/boot/limine/limine.conf"
    fi
    if [ -n "${RESOLUTION:-}" ]; then
        printf '\n    resolution: %s\n' "$RESOLUTION" >> "$root/boot/limine/limine.conf"
    fi
    local blob n=0
    for blob in "$@"; do
        cp "$blob" "$root/boot/microcode$n.bin"
        printf '\n    module_path: boot():/boot/microcode%s.bin#%s\n    module_string: microcode\n' \
            "$n" "$(b2sum "$blob" | cut -d' ' -f1)" >> "$root/boot/limine/limine.conf"
        n=$((n + 1))
        if [ "$blob" = "$VENDOR_UCODE/microcode.bin" ]; then
            # Both vendors ask for their licence to go with the files.
            mkdir -p "$root/licenses/microcode"
            cp firmware/microcode/* "$root/licenses/microcode/"
        fi
    done
    cp "$BUILD"/limine/limine-bios.sys "$BUILD"/limine/limine-bios-cd.bin "$BUILD"/limine/limine-uefi-cd.bin "$root/boot/limine/"
    cp "$BUILD"/limine/BOOTX64.EFI "$BUILD"/limine/BOOTIA32.EFI "$root/EFI/BOOT/"
    # Limine then refuses any other limine.conf, and limine.conf has the hash
    # of everything it loads.
    scripts/check-image.py --enroll "$root/boot/limine/limine.conf" \
        "$root"/boot/limine/limine-bios.sys "$root"/boot/limine/limine-uefi-cd.bin \
        "$root"/EFI/BOOT/BOOTX64.EFI "$root"/EFI/BOOT/BOOTIA32.EFI
    xorriso -as mkisofs -R -r -J \
        -b boot/limine/limine-bios-cd.bin -no-emul-boot -boot-load-size 4 -boot-info-table \
        -hfsplus -apm-block-size 2048 \
        --efi-boot boot/limine/limine-uefi-cd.bin -efi-boot-part --efi-boot-image --protective-msdos-label \
        "$root" -o "$out" 2>/dev/null
    "$BUILD/limine/limine" bios-install "$out" 2>/dev/null
    rm -rf "$root"
    echo "Built $out"
}

# Test-suite kernel first, then the normal one (so $TARGET ends as normal).
(cd kernel && cargo build --release --features ktest)
cp "$TARGET" "$BUILD/optimal-kernel-ktest"
(cd kernel && cargo build --release)
cp "$TARGET" "$BUILD/optimal-kernel"

make_iso "$BUILD/optimal-kernel" "$BUILD/optimal.iso" "" "$VENDOR_UCODE/microcode.bin"
# The image that ships fails the build unless that chain is whole.
scripts/check-image.py --prove "$BUILD/optimal.iso"
# And changed after it was built, which Limine has to refuse on BIOS too:
# another line in limine.conf, and another string in the kernel.
LC_ALL=C sed 's/^timeout: 3$/timeout: 2/' "$BUILD/optimal.iso" > "$BUILD/optimal-edited-config.iso"
LC_ALL=C sed 's/Optimal kernel/Optimal kernal/' "$BUILD/optimal.iso" > "$BUILD/optimal-edited-kernel.iso"
for edited in config kernel; do
    [ "$(cmp -l "$BUILD/optimal.iso" "$BUILD/optimal-edited-$edited.iso" | wc -l)" = 1 ]
done
# Other pixel formats and screen sizes for scripts/screen-test.sh, crash
# reports among them.
for mode in 1024x768x16 1024x768x24 640x480x32 3840x2160x32; do
    RESOLUTION="$mode" make_iso "$BUILD/optimal-kernel" "$BUILD/optimal-$mode.iso"
done
for mode in 640x480x32 3840x2160x32; do
    RESOLUTION="$mode" make_iso "$BUILD/optimal-kernel" "$BUILD/optimal-$mode-divide.iso" "crashtest=divide"
done
make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest.iso"
# The test suite after the kernel itself dirties the 8259s, I/O APICs and
# local APIC the way sloppy firmware leaves them (kernel/src/irq/dirt.rs).
make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest-irqdirt.iso" "irqdirt=pic,ioapic,lapic"
# The test suite with an IOMMU that the "firmware" left on, with DMA getting
# through it (kernel/src/iommu/dirt.rs).
for word in legacy scalable remap table small lost parts; do
    make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest-iommudirt-$word.iso" "iommudirt=$word"
done
# The TSC taken as invariant (so it is the clock under TCG), and with a
# CPUID claim 2000 ppm off (kernel/src/time/fake.rs).
make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest-tsc-invariant.iso" "tscfake=invariant"
make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest-tsc-claim.iso" "tscfake=invariant,claim+2000"
# TSC faults for the clocksource watchdog, from 3 s after it starts: the
# clock's TSC readings 2000 ppm fast, 1500 ppm slow, 200 ppm fast (under
# the 500 ppm limit, so it must be left alone), and 3 s back.
make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest-tsc-fast.iso" "tscfake=invariant,skew+2000"
make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest-tsc-slow.iso" "tscfake=invariant,skew-1500"
make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest-tsc-drift.iso" "tscfake=invariant,skew+200"
make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest-tsc-back.iso" "tscfake=invariant,back"
# Firmware leaving IA32_TSC_ADJUST set (optimal_time::adjust): -2^40
# (reset), 2^31 (first value reset) and 2^31 - 1 (last value kept).
make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest-tsc-adjust-neg.iso" "tscfake=adjust-1099511627776"
make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest-tsc-adjust-past.iso" "tscfake=adjust+2147483648"
make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest-tsc-adjust-kept.iso" "tscfake=adjust+2147483647"
# The other CPUs' TSCs far from the boot CPU's, one that can be put right and
# one that can't, and CPUs that fail to start (kernel/src/cpus/fake.rs).
make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest-cpuskew.iso" "tscfake=invariant cpuskew=-123456789"
make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest-cpuskew-stuck.iso" "tscfake=invariant cpuskew=70000000000,stuck"
make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest-cpufault-silent.iso" "cpufault=1,silent"
make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest-cpufault-late.iso" "cpufault=2,late"
make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest-cpufault-stuck.iso" "cpufault=3,stuck"
# Timer events without the LAPIC timer (kernel/src/timer.rs, notimer=):
# from the HPET, and with the HPET ruled out too, from the PIT.
make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest-notimer-lapic.iso" "notimer=lapic"
make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest-notimer-lapic-hpet.iso" "notimer=lapic,hpet"
# HPET events by one route each (kernel/src/timer/hpet.rs): FSB ruled out
# (an I/O APIC input, or legacy replacement where none is free), FSB and
# the I/O APIC ruled out (legacy replacement), and legacy replacement
# ruled out (on QEMU's pc machine without msi=on: the PIT).
make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest-notimer-lapic-fsb.iso" "notimer=lapic,hpet-fsb"
make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest-notimer-lapic-fsb-ioapic.iso" "notimer=lapic,hpet-fsb,hpet-ioapic"
make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest-notimer-lapic-legacy.iso" "notimer=lapic,hpet-legacy"
# HPET events timed against a TSC clock (under TCG, by tscfake=invariant):
# the 10 s refinement moves the HPET's rate with the clock, and when the
# TSC is faked 2000 ppm fast the watchdog's fallback carries it across.
make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest-tsc-invariant-notimer-lapic.iso" "tscfake=invariant notimer=lapic"
make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest-tsc-fast-notimer-lapic.iso" "tscfake=invariant,skew+2000 notimer=lapic"
# CPU microcode (kernel/src/microcode.rs): made-up updates for a Haswell and
# an EPYC Rome, the same blob cut short, and two blobs where one is allowed.
python3 scripts/microcode-test-blob.py "$BUILD/microcode-test"
make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest-microcode.iso" "" "$BUILD/microcode-test/good.bin"
make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest-microcode-cut.iso" "" "$BUILD/microcode-test/cut.bin"
make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest-microcode-twice.iso" "" "$BUILD/microcode-test/good.bin" "$BUILD/microcode-test/good.bin"
# And the vendors' real files, as the shipped image has them.
make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest-microcode-vendor.iso" "" "$VENDOR_UCODE/microcode.bin"
# A device pulled out of a hotplug port and others put in
# (kernel/src/dma/swap.rs).
make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest-hotplug.iso" "hotplug=1"
# A device that causes faults as fast as it can (kernel/src/iommu/storm.rs).
make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest-faultstorm.iso" "faultstorm=1"
# A device that attacks memory (kernel/src/iommu/hostile.rs).
make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest-hostile.iso" "hostile=1"
# For many boots in a row (scripts/boots-test.py): the shipped kernel, and
# the test kernel, which says where it is, without its tests.
TIMEOUT=0 make_iso "$BUILD/optimal-kernel" "$BUILD/optimal-boots.iso" "" "$VENDOR_UCODE/microcode.bin"
TIMEOUT=0 make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest-boots.iso" "boots=1"
# The timing samples the kernel's random numbers start from, written on the
# serial port for scripts/entropy-test.py.
make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest-jitter.iso" "jitter=1000000"
# The normal kernel, writing its clock on the serial port once a second for
# scripts/drift-test.py: 10 minutes for a measurement, 1 to see it work.
make_iso "$BUILD/optimal-kernel" "$BUILD/optimal-drift.iso" "drift=600"
make_iso "$BUILD/optimal-kernel" "$BUILD/optimal-drift-short.iso" "drift=60"
# And with its clock 200 ppm fast, under what the watchdog acts on: the
# script has to find that.
make_iso "$BUILD/optimal-kernel-ktest" "$BUILD/optimal-ktest-drift-fast.iso" "tscfake=invariant,skew+200 drift=60"
for name in "${!CRASHTESTS[@]}"; do
    make_iso "$BUILD/optimal-kernel" "$BUILD/crash-$name.iso" "crashtest=$name"
done
