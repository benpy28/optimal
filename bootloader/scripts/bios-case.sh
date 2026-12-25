#!/usr/bin/env bash
# bios-case.sh [case...]
# Boots Optimal Boot's BIOS stage under QEMU's SeaBIOS for each case and
# checks what it reports on COM1. A good boot hands over to the conformance
# kernel, which must print "OPTIMAL-CONFORMANCE: PASS" with no fatal error
# from the loader; a refusal case must end with its own named fatal error
# and must NOT reach the handoff.
#
# Layouts and file systems:  gpt (FAT32)  gpt-fat16  gpt-fat12  mbr (FAT16)
#                            mbr-fat32  mbr-fat12
# Controllers and machines:  i440fx (PIIX IDE)  virtio  nvme  usb  scsi
# 4 KiB-sector disks (NVMe): 4kn (GPT, FAT32)  4kn-fat16  4kn-fat12  4kn-mbr
#                            4kn-gpt-primary-damaged  4kn-damaged-stage2
#                            4kn-as-512, 512-as-4kn (the image shown to the
#                            BIOS with the other sector size: refused)
# CDs (El Torito):           cd (AHCI)  cd-i440fx (PIIX IDE)  cd-usb  cd-scsi
#                            cd-fat16  cd-tampered-kernel  cd-damaged-stage2
#                            cd-stage2-missing  cd-no-info-table
#                            cd-no-efi-image
# Memory and options:        tiny (128 MiB)  big (6 GiB: files above 4 GiB)
#                            kaslr-off  menu (2 entries, 1 s countdown)
# The handoff:               smp (8 CPUs: the APs start from below 1 MiB)
#                            headless (no VGA: no VBE, no framebuffer)
# The reference:             limine limine-smp (the same conformance kernel
#                            booted by Limine's BIOS stage from its hybrid
#                            ISO: a check that fails there is a bug in the
#                            check, as in conformance-case.sh)
# Damage and tampering:      tampered-kernel  tampered-module tampered-config
#                            missing-sig  foreign-config  damaged-stage2
#                            stage2-missing  not-installed  gpt-primary-damaged
#                            gpt-both-damaged
# Anti-rollback (SVN):       svn-below (config SVN 0, built-in minimum 1)
#                            svn-raised, svn-raised-below (stage built with
#                            minimum 5; config SVN 5 boots, 4 is refused)
set -euo pipefail
cd "$(dirname "$0")/.."
OUT=$(mkdir -p ../build/ob && cd ../build/ob && pwd)
ALL="gpt gpt-fat16 gpt-fat12 mbr mbr-fat32 mbr-fat12 i440fx virtio nvme usb scsi
     4kn 4kn-fat16 4kn-fat12 4kn-mbr 4kn-gpt-primary-damaged 4kn-damaged-stage2 4kn-as-512 512-as-4kn
     cd cd-i440fx cd-usb cd-scsi cd-fat16 cd-tampered-kernel cd-damaged-stage2 cd-stage2-missing cd-no-info-table cd-no-efi-image
     tiny big kaslr-off menu smp headless limine limine-smp
     tampered-kernel tampered-module tampered-config missing-sig foreign-config damaged-stage2 stage2-missing
     not-installed gpt-primary-damaged gpt-both-damaged svn-below svn-raised svn-raised-below"
cases="${*:-$ALL}"
SIGN=target/release/optimal-boot-sign
GOOD="OPTIMAL-CONFORMANCE: PASS"
HANDOFF="OPTIMAL-BOOT: handing over to the kernel"

python3 -c "import sys; sys.stdout.buffer.write(bytes((i*167+13)&0xff for i in range(100003)))" > "$OUT/pattern"
export OB_REVISION=5 OB_EXPECT_CMDLINE="conformance case=bios" OB_EXPECT_MODULES=1 OB_FIRMWARE=bios
# One kernel per layout: each checks the boot volume's media fields.
OB_EXPECT_VOLUME=gpt-bios scripts/build-conformance.sh "$OUT/conformance-bios-gpt"
OB_EXPECT_VOLUME=mbr scripts/build-conformance.sh "$OUT/conformance-bios-mbr"
OB_EXPECT_VOLUME=optical scripts/build-conformance.sh "$OUT/conformance-bios-cd"
cargo build -q --release -p optimal-boot-sign

# flip <file> <byte offset>: XOR one byte with 0x01.
flip() {
    python3 - "$1" "$2" <<'PY'
import sys
f = open(sys.argv[1], 'r+b'); f.seek(int(sys.argv[2])); b = f.read(1); f.seek(int(sys.argv[2])); f.write(bytes([b[0] ^ 1]))
PY
}
# The boot volume inside the image (mtools offset syntax).
vol_of() {
    case "${LAYOUT:-gpt}" in
        mbr) echo "$1@@1M" ;;
        cd) echo "$1@@$(iso_offset "$1" /esp.img)" ;;
        *) echo "$1@@2M" ;;
    esac
}
# iso_offset <iso> <file>: where in the image the file's bytes start.
iso_offset() {
    local lba
    lba=$(xorriso -indev "$1" -find "$2" -exec report_lba -- 2>/dev/null | awk -F, '/^File data lba/ { print $2 + 0 }')
    echo $(( lba * 2048 ))
}

status=0
for c in $cases; do
    img="$OUT/bios-$c.img"
    log="$OUT/bios-$c.log"
    LAYOUT=gpt FAT="" SECTOR=512 EXTRA_ENV=() REF=""
    QEMU=(-machine q35 -m 512M)
    drive=(-drive format=raw,file="$img")
    expect="$GOOD"      # the line the case must print
    want=()             # further lines it must print
    want_re=""          # an extended regex it must print
    nvme4k=(-drive format=raw,file="$img",if=none,id=d0
        -device nvme,drive=d0,serial=ob0,logical_block_size=4096,physical_block_size=4096)
    refuse=""           # set: the case must stop with this fatal instead
    case "$c" in
        gpt) want=("Boot volume: GPT partition 2" "Files: kernel and 1 module(s) match" "ok smbios") ;;
        gpt-fat16) FAT=16 ;;
        gpt-fat12) FAT=12 ;;
        mbr) LAYOUT=mbr; want=("Boot volume: MBR partition 1") ;;
        mbr-fat32) LAYOUT=mbr FAT=32 ;;
        mbr-fat12) LAYOUT=mbr FAT=12 ;;
        i440fx) QEMU=(-machine pc -m 512M) ;;
        virtio) drive=(-drive format=raw,file="$img",if=virtio) ;;
        nvme) drive=(-drive format=raw,file="$img",if=none,id=d0 -device nvme,drive=d0,serial=ob0) ;;
        usb) drive=(-device qemu-xhci -drive format=raw,file="$img",if=none,id=d0 -device usb-storage,drive=d0) ;;
        scsi) drive=(-device virtio-scsi-pci -drive format=raw,file="$img",if=none,id=d0 -device scsi-hd,drive=d0) ;;
        4kn) SECTOR=4096; drive=("${nvme4k[@]}"); want=("Boot volume: GPT partition 2" "sectors of 4096 bytes at LBA 512") ;;
        4kn-fat16) SECTOR=4096 FAT=16; drive=("${nvme4k[@]}") ;;
        4kn-fat12) SECTOR=4096 FAT=12; drive=("${nvme4k[@]}") ;;
        4kn-mbr) SECTOR=4096 LAYOUT=mbr; drive=("${nvme4k[@]}"); want=("Boot volume: MBR partition 1" "sectors of 4096 bytes at LBA 256") ;;
        4kn-gpt-primary-damaged) SECTOR=4096; drive=("${nvme4k[@]}"); want=("WARNING: the primary GPT is damaged; using the backup copy") ;;
        4kn-damaged-stage2) SECTOR=4096; drive=("${nvme4k[@]}"); refuse="stage 2 is damaged: its CRC does not match" ;;
        4kn-as-512) SECTOR=4096; drive=(-drive format=raw,file="$img",if=none,id=d0 -device nvme,drive=d0,serial=ob0); refuse="stage 1: stage 2 missing" ;;
        512-as-4kn) drive=("${nvme4k[@]}"); refuse="stage 1: stage 2 missing" ;;
        cd) LAYOUT=cd; drive=(-cdrom "$img"); want=("Boot volume: CD, UEFI boot image at LBA") ;;
        cd-i440fx) LAYOUT=cd; QEMU=(-machine pc -m 512M); drive=(-cdrom "$img") ;;
        cd-usb) LAYOUT=cd; drive=(-device qemu-xhci -drive media=cdrom,format=raw,file="$img",if=none,id=d0 -device usb-storage,drive=d0) ;;
        cd-scsi) LAYOUT=cd; drive=(-device virtio-scsi-pci -drive media=cdrom,format=raw,file="$img",if=none,id=d0 -device scsi-cd,drive=d0) ;;
        cd-fat16) LAYOUT=cd FAT=16; drive=(-cdrom "$img") ;;
        cd-tampered-kernel) LAYOUT=cd; drive=(-cdrom "$img"); refuse="/boot/optimal-kernel: SHA-512 does not match the signed config" ;;
        cd-damaged-stage2) LAYOUT=cd; drive=(-cdrom "$img"); refuse="stage 2 is damaged: its CRC does not match" ;;
        cd-stage2-missing) LAYOUT=cd; drive=(-cdrom "$img"); refuse="CD stage 1: stage 2 missing" ;;
        cd-no-info-table) LAYOUT=cd; EXTRA_ENV=(NO_INFO_TABLE=1); drive=(-cdrom "$img"); refuse="CD stage 1: no boot information table" ;;
        cd-no-efi-image) LAYOUT=cd; EXTRA_ENV=(NO_EFI=1); drive=(-cdrom "$img"); refuse="the disc's boot catalog has no UEFI image" ;;
        tiny) QEMU=(-machine q35 -m 128M) ;;
        # Files are allocated from the top of RAM, so with 6 GiB they land
        # above 4 GiB, past what stage 2's boot page tables map.
        big) QEMU=(-machine q35 -m 6G); want_re="kernel file at 0x[1-9a-f][0-9a-f]{8,}\)" ;;
        smp) QEMU=(-machine q35 -m 2G -smp 8); want=("MP: 8 processor(s)") ;;
        headless) QEMU+=(-vga none); want=("Framebuffer: none") ;;
        limine) REF=1; want=("info bootloader: Limine") ;;
        limine-smp) REF=1; QEMU=(-machine q35 -m 2G -smp 8); want=("info bootloader: Limine" "info mp: 8 CPUs") ;;
        kaslr-off) EXTRA_ENV=(CONFIG_EXTRA="kaslr off"); want=("KASLR off") ;;
        menu) EXTRA_ENV=(TIMEOUT=1 SECOND_ENTRY=1); want=("Booting \"Optimal\" in 1 s" "Booting: Optimal") ;;
        tampered-kernel) refuse="/boot/optimal-kernel: SHA-512 does not match the signed config" ;;
        tampered-module) refuse="/boot/pattern: SHA-512 does not match the signed config" ;;
        tampered-config) refuse="config signature is invalid" ;;
        missing-sig) refuse="optimal-boot.conf.sig: file not found (the config must be signed)" ;;
        foreign-config) refuse="config is signed by a key this loader does not trust" ;;
        damaged-stage2) refuse="stage 2 is damaged: its CRC does not match" ;;
        stage2-missing) refuse="stage 1: stage 2 missing" ;;
        not-installed) refuse="stage 1: not installed" ;;
        gpt-primary-damaged) want=("WARNING: the primary GPT is damaged; using the backup copy") ;;
        gpt-both-damaged) refuse="both GPT headers are damaged" ;;
        svn-below) EXTRA_ENV=(CONFIG_SVN=0); refuse="config SVN 0 is below the floor 1 (the loader's built-in minimum)" ;;
        svn-raised) EXTRA_ENV=(OPTIMAL_BOOT_MIN_CONFIG_SVN=5 CONFIG_SVN=5); want=("SVN: loader 1, config 5, floor 5") ;;
        svn-raised-below) EXTRA_ENV=(OPTIMAL_BOOT_MIN_CONFIG_SVN=5 CONFIG_SVN=4)
            refuse="config SVN 4 is below the floor 5 (the loader's built-in minimum)" ;;
        *) echo "unknown case $c"; exit 2 ;;
    esac
    kernel="$OUT/conformance-bios-$LAYOUT"
    if [ -n "$REF" ]; then
        img="$OUT/bios-$c.iso"
        CMDLINE="$OB_EXPECT_CMDLINE" MODULES="$OUT/pattern" scripts/limine-image.sh "$kernel" "$img"
        drive=(-cdrom "$img")
    else
        env LAYOUT="$LAYOUT" SECTOR="$SECTOR" ${FAT:+FAT=$FAT} "${EXTRA_ENV[@]}" KERNEL="$kernel" CMDLINE="$OB_EXPECT_CMDLINE" \
            MODULES="$OUT/pattern" scripts/bios-image.sh "$img" >/dev/null
    fi
    vol=$(LAYOUT=$LAYOUT vol_of "$img")
    case "$c" in
        tampered-kernel|cd-tampered-kernel)
            mcopy -n -i "$vol" ::boot/optimal-kernel "$OUT/k.tmp"; flip "$OUT/k.tmp" 4096
            mcopy -o -i "$vol" "$OUT/k.tmp" ::boot/optimal-kernel ;;
        tampered-module)
            mcopy -n -i "$vol" ::boot/pattern "$OUT/m.tmp"; flip "$OUT/m.tmp" 50000
            mcopy -o -i "$vol" "$OUT/m.tmp" ::boot/pattern ;;
        tampered-config)
            mcopy -n -i "$vol" ::boot/optimal-boot.conf "$OUT/c.tmp"; echo "# edited" >> "$OUT/c.tmp"
            mcopy -o -i "$vol" "$OUT/c.tmp" ::boot/optimal-boot.conf ;;
        missing-sig) mdel -i "$vol" ::boot/optimal-boot.conf.sig ;;
        foreign-config)
            "$SIGN" keygen "$OUT/foreign.secret" "$OUT/foreign.pub" >/dev/null
            mcopy -n -i "$vol" ::boot/optimal-boot.conf "$OUT/c.tmp"
            "$SIGN" sign "$OUT/foreign.secret" "$OUT/c.tmp"
            mcopy -o -i "$vol" "$OUT/c.tmp.sig" ::boot/optimal-boot.conf.sig ;;
        # On a CD, stage 2 is one sector into the BIOS boot image.
        cd-damaged-stage2) flip "$img" $(( $(iso_offset "$img" /bios.img) + 2048 + 0x4000 )) ;;
        cd-stage2-missing) flip "$img" $(( $(iso_offset "$img" /bios.img) + 2048 )) ;;
        # Stage 2 is at 1 MiB (the BIOS boot partition): change a byte of its code.
        damaged-stage2|4kn-damaged-stage2) flip "$img" $(( 0x100000 + 0x4000 )) ;;
        stage2-missing) flip "$img" $(( 0x100000 )) ;;
        not-installed) printf '\0\0' | dd of="$img" bs=1 seek=$((0x1b0)) conv=notrunc status=none ;;
        gpt-primary-damaged|4kn-gpt-primary-damaged) flip "$img" $(( SECTOR + 60 )) ;;
        gpt-both-damaged)
            flip "$img" $(( 512 + 60 ))
            flip "$img" $(( $(stat -c %s "$img") - 512 + 60 )) ;;
    esac
    scripts/run-qemu.sh "$log" 300 "${QEMU[@]}" "${drive[@]}"
    ok=1
    if [ -n "$refuse" ]; then
        grep -aqF "OPTIMAL-BOOT: FATAL: " "$log" && grep -a "OPTIMAL-BOOT: FATAL: " "$log" | grep -aqF "$refuse" || ok=0
        if grep -aqF "$HANDOFF" "$log"; then ok=0; fi
    else
        grep -aqF "$expect" "$log" || ok=0
        if grep -aq "OPTIMAL-BOOT: FATAL: \|^FAIL" "$log"; then ok=0; fi
        if [ -n "$want_re" ] && ! grep -aqE "$want_re" "$log"; then echo "  missing: /$want_re/"; ok=0; fi
        for w in "${want[@]}"; do grep -aqF "$w" "$log" || { echo "  missing: $w"; ok=0; }; done
    fi
    if [ "$ok" = 1 ]; then
        echo "bios $c: ok"
    else
        echo "bios $c: FAILED"; tail -15 "$log" | sed 's/^/  | /'
        status=1
    fi
done
exit $status
