#!/usr/bin/env bash
# Tough but realistic conditions: boots the kernel (with its in-kernel test
# suite) on machines that are deliberately awkward, the way real PCs are.
#
#   - CPUs from 2008 Core 2 to current Xeon and EPYC, with security features
#     missing, 5-level paging, Atom/E-core parts, emulated (slow) CPUs
#   - Odd core topologies, NUMA layouts including a node with no memory
#   - Odd memory: tiny, huge, not a round number, split around the 4 GiB hole,
#     extra DIMMs
#   - Firmware quirks: no HPET, no ACPI, different OVMF builds, Secure Boot
#   - A host that is fighting us for CPU: every vCPU squeezed onto one host
#     core, and the whole host loaded with stress-ng
#
# A "boot" scenario passes only if the full kernel test suite passes with zero
# failures, the kernel's ACPI line is there and reports no warnings,
# interrupts came on with no warnings, every CPU the firmware lists is
# running, and the clocks came up with no
# warnings; a "boot:<regex>[ && <regex>...]"
# scenario instead needs every regex to match a line of the log (the
# machine's expected ACPI summary and warnings), and the same `interrupts:`
# and `time:` lines unless one of its regexes names its own. A "refuse" scenario (Secure Boot attacks) passes only if the
# firmware or bootloader refuses it with the expected message and the kernel
# never runs. Nothing may hang, and nothing may panic.
#
# The kernel test suite run in every scenario includes fault injection
# (failed frame allocations, 1b) and checks of the ACPI reader (1c). Quirky
# ACPI tables (duplicates, unknown signatures, a long root table, a 64 KiB
# table) are added with -acpitable, and each such run must print exactly the
# ACPI summary and warnings expected. Broken ACPI tables (bad checksums, a
# broken XSDT or RSDP, junk in the MADT, a misaligned HPET, FADT pointers
# that disagree or point into PCI configuration space) are made in RAM by
# the firmware-quirk injector (bootloader/quirk) just before the kernel
# starts, on UEFI disk images from scripts/quirk-image.sh; each must print
# exactly the expected summary and warnings too. Interrupt controllers left
# dirty (8259s on the BIOS vectors and unmasked, every I/O APIC pin live,
# local APIC LVTs live with a raised TPR, x2APIC on, the local APIC
# globally disabled) must be cleaned up and reported exactly. More
# conditions join as the kernel grows: timer jitter (1c3), disk power cuts
# and IO errors (Phase 4).
#
# REPEAT=N runs every scenario N times (the nightly soak uses a bigger N).
# ONLY=<regex> runs only scenarios whose name matches.
set -uo pipefail
cd "$(dirname "$0")/.."
source scripts/qemu.sh

REPEAT="${REPEAT:-1}"
# Evidence (CI, 2026-11-21): with 64 vCPUs on a 4-core runner, KVM on the
# Ubuntu 24.04 runners now and then stops the VM with "internal-error"
# while the firmware (SeaBIOS or OVMF) is still setting up PCI, before any
# bootloader runs; it has failed two attempts in a row once. It has also
# stopped (run 44901087659) after Limine's menu but before the kernel's
# first line, still on the firmware's page tables (CR3 0x7f801000, RIP
# 0x7ecffc24, firmware code selector 0x38). That matches
# a host-side race between vCPUs and firmware memory remapping, not
# anything in this repository, so such failures get up to 3 attempts.
PLATFORM_ATTEMPTS="${PLATFORM_ATTEMPTS:-3}"
ONLY="${ONLY:-.}"
LOGDIR=build/tough-logs
mkdir -p "$LOGDIR"
ISO=build/optimal-ktest.iso
KVM=no
if [ -w /dev/kvm ]; then KVM=yes; fi

# Record the host, so platform failures can be matched to runner types.
echo "host: $(grep -m1 'model name' /proc/cpuinfo | cut -d: -f2- | sed 's/^ *//'), $(nproc) cores, kernel $(uname -r), $(qemu-system-x86_64 --version | head -1)"

pass=0
fail=0
skipped=0
failed=()
platform=()

# scenario <name> <expect> <iso> <firmware> <machine> <mem> <smp> <timeout> <accel: kvm|tcg> [-- extra qemu args]
# <expect> is "boot", "boot:<regex>[ && <regex>...]" or
# "refuse:<text the refusal must contain>".
scenario() {
    local name="$1" expect="$2" iso="$3" fw="$4" machine="$5" mem="$6" smp="$7" timeout="$8" accel="$9"
    shift 9
    [ "${1:-}" = "--" ] && shift
    [[ "$name" =~ $ONLY ]] || return 0
    if [ ! -f "$iso" ]; then
        echo "SKIP: $name ($iso not built)"
        skipped=$((skipped + 1))
        return 0
    fi
    if [ -n "$QEMU_HOSTILE" ] && [ ! -x build/qemu-10.2/qemu ]; then
        echo "SKIP: $name (scripts/fetch-qemu.sh not run)"
        skipped=$((skipped + 1))
        return 0
    fi
    QEMU_EXTRA=("$@")
    if [ "$accel" = tcg ] || [ "$KVM" = no ]; then
        QEMU_ACCEL=(-accel "tcg,thread=multi")
        # TCG is several times slower; give it room, but still catch hangs.
        timeout=$((timeout * 3))
    else
        QEMU_ACCEL=(-accel kvm)
        # Default to the host CPU unless the scenario picked a model.
        if ! printf '%s\n' "$@" | grep -qx -- -cpu; then QEMU_ACCEL+=(-cpu host); fi
    fi

    local run log ok attempt why
    for run in $(seq 1 "$REPEAT"); do
        log="$LOGDIR/$name-run$run.log"
        local start=$SECONDS
        for attempt in $(seq 1 "$PLATFORM_ATTEMPTS"); do
            run_qemu "$iso" "$log" "$fw" "$machine" "$mem" "$smp" "$timeout"
            ok=no
            if [[ "$expect" == boot* ]]; then
                if boot_ok "$log" "$expect"; then
                    ok=yes
                fi
            else
                why="${expect#refuse:}"
                if grep -qF "$why" "$log" && ! grep -q "Optimal kernel" "$log"; then
                    ok=yes
                fi
            fi
            [ "$ok" = yes ] && break
            # A failure is only blamed on the platform (firmware, hypervisor
            # or the third-party bootloader) when it provably happened before
            # our kernel ran: no kernel output at all, and the VM died with a
            # hypervisor internal error or the CPU never reached 64-bit mode. Such a
            # run is retried, up to PLATFORM_ATTEMPTS attempts in all; if every
            # attempt fails the scenario fails. Our code never ran on a failed
            # attempt, so a retry can't hide a kernel bug: the kernel's tests
            # still have to pass in full on the attempt that boots.
            why=$(platform_failure "$log")
            if [ "$attempt" -lt "$PLATFORM_ATTEMPTS" ] && [ -n "$why" ]; then
                echo "PLATFORM: $name run $run attempt $attempt: $why; retrying"
                platform+=("$name-run$run attempt $attempt: $why")
                mv "$log" "$log.platform-attempt$attempt"
                continue
            fi
            break
        done
        if [ "$ok" = yes ]; then
            pass=$((pass + 1))
            echo "PASS: $name run $run ($((SECONDS - start))s)"
            rm -f "$log"
        else
            fail=$((fail + 1))
            failed+=("$name-run$run")
            echo "FAIL: $name run $run ($((SECONDS - start))s)"
            # The start (firmware and Limine) and the end (the hang report)
            # say where it died.
            head -n 25 "$log" 2>/dev/null
            echo "[...]"
            # The failing test and its message, wherever they are.
            grep -aE -A4 "KTEST FAIL|KERNEL PANIC" "$log" 2>/dev/null
            # What the clock and timer chose, and the tests before it.
            echo "[clock and timer lines, and the last tests]"
            grep -aE "^(cpus|time|timer|refine|watchdog|tscfake):" "$log" 2>/dev/null
            grep -aE "^(KTEST|ktest:)" "$log" 2>/dev/null | tail -n 12
            grep -E "KVM internal error|Suberror|emulation failure|extra data" "$log" 2>/dev/null
            tail -n 40 "$log" 2>/dev/null
        fi
    done
    QEMU_EXTRA=()
    QEMU_ACCEL=("${ACCEL[@]}")
    QEMU_WRAP=()
    QEMU_SEND=()
}

has_uefi() { [ -n "$OVMF" ]; }

# Bus mastering is off on every bridge and function, but for what a
# scenario says is left on.
DMA_ALL_OFF='^dma: .*; left on: 0 functions, 0 bridges above them, 0 exposed; 0 warnings$'
# boot_ok <log> <expect>: the kernel test suite passed in full, and the ACPI
# expectations hold (see the top of this file). Prints what is missing.
boot_ok() {
    local log="$1" expect="$2" rest re
    grep -qE "OPTIMAL: ktest [0-9]+ passed, 0 failed" "$log" || return 1
    ! grep -qE "KTEST FAIL|KERNEL PANIC|EXCEPTION|^HOST MEMORY:" "$log" || return 1
    if [ "$expect" = boot ]; then
        rest='^acpi: (XSDT|RSDT) rev .*; 0 warnings$'
    else
        rest="${expect#boot:}"
    fi
    if [[ "$rest" != *"microcode:"* ]]; then
        rest="$rest && ^microcode: .*; 0 warnings\$"
    fi
    if [[ "$rest" != *"cpus:"* ]]; then
        rest="$rest && ^cpus: ([0-9]+) of \\1 online.*; 0 warnings\$"
    fi
    if [[ "$rest" != *"interrupts:"* ]]; then
        rest="$rest && ^interrupts: on; 0 warnings\$"
    fi
    if [[ "$rest" != *"time:"* ]]; then
        rest="$rest && ^time: reference .*; 0 warnings\$"
    fi
    if [[ "$rest" != *"timer:"* ]]; then
        rest="$rest && ^timer: lapic [0-9.]+ MHz .*; events (tsc-deadline|lapic one-shot); .*; 0 warnings\$"
    fi
    if [[ "$rest" != *"refine:"* ]]; then
        rest="$rest && ^refine: .*; 0 warnings\$"
    fi
    if [[ "$rest" != *"watchdog:"* ]]; then
        rest="$rest && ^watchdog: .*; 0 warnings\$"
    fi
    if [[ "$rest" != *"pci:"* ]]; then
        rest="$rest && ^pci: (ecam, |legacy ports ).*; 0 warnings\$"
    fi
    if [[ "$rest" != *"iommu: "* ]]; then
        rest="$rest && ^iommu: none .*; 0 warnings\$"
    fi
    if [[ "$rest" != *"dma: "* ]]; then
        rest="$rest && $DMA_ALL_OFF"
    fi
    while :; do
        re="${rest%% && *}"
        if ! grep -qE -- "$re" "$log"; then
            echo "EXPECTED a line matching: $re"
            grep "^microcode" "$log"
            grep -E "^(acpi|cpus|apic|ioapic|pic|interrupts|irqdirt|iommudirt|time|timer|refine|watchdog|tscfake|pci|iommu|dma|OPTIMAL-QUIRK)" "$log"
            return 1
        fi
        [ "$re" = "$rest" ] && return 0
        rest="${rest#* && }"
    done
}

# Extra ACPI tables for the quirky-ACPI scenarios.
AQ=build/acpi-quirks
python3 scripts/acpi-quirk-tables.py "$AQ"

# Prints why a failed boot is the platform's fault, or nothing if it isn't
# provably so (see the comment in scenario).
platform_failure() {
    local log="$1"
    # Any line from our kernel means our code ran: never the platform's fault.
    # (Limine's own menu prints the entry name "Optimal", so that word alone
    # is not evidence; the kernel's first line is "Optimal kernel <version>".)
    if grep -qE "Optimal kernel|OPTIMAL:|KERNEL PANIC|EXCEPTION|KTEST" "$log"; then
        return 0
    fi
    local where="inside the firmware"
    grep -q "Limine" "$log" && where="inside the firmware or Limine, before the kernel ran"
    if grep -q "VM status: paused (internal-error)" "$log"; then
        echo "hypervisor internal error $where"
    elif sed -n '/^--- hang report/,$p' "$log" | grep -q "^EFER=0000000000000000"; then
        echo "firmware crashed before entering 64-bit mode"
    fi
}

# ---------------------------------------------------------------------------
# CPU models. Emulated (TCG) so each gets exactly its own feature set, even
# features the CI host lacks, and so every one of them is also a slow CPU.
# ---------------------------------------------------------------------------
for cpu in \
    qemu64 core2duo Nehalem Westmere SandyBridge IvyBridge Haswell Broadwell \
    Skylake-Client Skylake-Server Cascadelake-Server Icelake-Server \
    SapphireRapids GraniteRapids Denverton Snowridge SierraForest \
    Opteron_G1 Opteron_G3 Opteron_G5 phenom EPYC EPYC-Rome EPYC-Milan EPYC-Genoa \
    max; do
    scenario "cpu-$cpu-bios" boot "$ISO" bios q35 512M 2 40 tcg -- -cpu "$cpu"
done
if has_uefi; then
    for cpu in qemu64 Nehalem Skylake-Client EPYC-Genoa SierraForest max; do
        scenario "cpu-$cpu-uefi" boot "$ISO" uefi q35 512M 2 40 tcg -- -cpu "$cpu"
    done
fi
# Security features switched off or missing, as some firmware and VMs do.
scenario "cpu-no-smep-smap-umip" boot "$ISO" bios q35 512M 2 40 tcg -- -cpu max,-smep,-smap,-umip
scenario "cpu-no-nx" boot "$ISO" bios q35 512M 2 40 tcg -- -cpu qemu64,-nx
# 5-level paging (57-bit addresses), on newer Xeons and EPYCs.
scenario "cpu-la57-bios" boot "$ISO" bios q35 512M 2 40 tcg -- -cpu max,+la57
has_uefi && scenario "cpu-la57-uefi" boot "$ISO" uefi q35 512M 2 40 tcg -- -cpu max,+la57
# 1 and 16 emulated cores on old and new chipsets: slow CPUs, lots of them.
scenario "slow-tcg-smp16" "boot:^acpi: .*; 16 CPUs \(0 off.*; 0 warnings$" "$ISO" bios q35 1G 16 40 tcg
scenario "slow-tcg-pc-smp1" "boot:^acpi: RSDT .*; 1 CPUs \(0 off.*; 0 warnings$" "$ISO" bios pc 256M 1 40 tcg

# ---------------------------------------------------------------------------
# Core topologies and NUMA.
# ---------------------------------------------------------------------------
scenario "topo-2s-2c-2t" boot "$ISO" bios q35 1G 8,sockets=2,cores=2,threads=2 30 kvm
scenario "topo-6-cores-not-pow2" boot "$ISO" bios q35 1G 6,sockets=2,cores=3,threads=1 30 kvm
scenario "topo-2-of-8-present" "boot:^acpi: .*; 2 CPUs \(6 off, 0 hot-add.*; 0 warnings$" "$ISO" bios q35 1G 2,maxcpus=8 30 kvm
scenario "topo-dies" boot "$ISO" bios q35 1G 8,sockets=1,dies=2,cores=4,threads=1 30 kvm
# 64 vCPUs run under TCG. QEMU itself warns that 64 exceeds what KVM
# supports on the 4-core CI runners, and there KVM stops the firmware with
# an internal error on most attempts: in OVMF at the same address (RIP
# 0x7ecffc20/24) and in SeaBIOS's VGA option ROM (CS=c000, port writes to
# 0x3c4/0x3ce), three attempts in a row in runs 44902042113 and
# 44903476305, long before Limine runs. TCG still boots the kernel with all
# 64 CPUs on both firmwares, without the host bug; heavy oversubscription
# under KVM is covered by the contention scenarios.
scenario "topo-64-cores" "boot:^acpi: .*; 64 CPUs \(0 off.*; 0 warnings$" "$ISO" bios q35 2G 64 30 tcg
has_uefi && scenario "topo-64-cores-uefi" "boot:^acpi: XSDT .*; 64 CPUs \(0 off.*; 0 warnings$" "$ISO" uefi q35 2G 64 30 tcg

numa2=(-object memory-backend-ram,id=m0,size=1G -object memory-backend-ram,id=m1,size=1G
    -numa node,nodeid=0,cpus=0-1,memdev=m0 -numa node,nodeid=1,cpus=2-3,memdev=m1)
scenario "numa-2-nodes" boot "$ISO" bios q35 2G 4 30 kvm -- "${numa2[@]}"
has_uefi && scenario "numa-2-nodes-uefi" boot "$ISO" uefi q35 2G 4 30 kvm -- "${numa2[@]}"
# Lopsided nodes, a node with CPUs but no memory, and custom distances.
numa4=(-object memory-backend-ram,id=m0,size=256M -object memory-backend-ram,id=m1,size=1792M
    -object memory-backend-ram,id=m2,size=1G
    -numa node,nodeid=0,cpus=0,memdev=m0 -numa node,nodeid=1,cpus=1-3,memdev=m1
    -numa node,nodeid=2,cpus=4-5 -numa node,nodeid=3,cpus=6-7,memdev=m2
    -numa dist,src=0,dst=1,val=21 -numa dist,src=0,dst=2,val=31 -numa dist,src=0,dst=3,val=41
    -numa dist,src=1,dst=2,val=21 -numa dist,src=1,dst=3,val=31 -numa dist,src=2,dst=3,val=21)
scenario "numa-4-lopsided-memoryless" boot "$ISO" bios q35 3G 8 30 kvm -- "${numa4[@]}"
has_uefi && scenario "numa-4-lopsided-memoryless-uefi" boot "$ISO" uefi q35 3G 8 30 kvm -- "${numa4[@]}"

# ---------------------------------------------------------------------------
# Odd memory.
# ---------------------------------------------------------------------------
scenario "mem-96M-tiny" boot "$ISO" bios q35 96M 1 30 kvm
scenario "mem-129M-odd" boot "$ISO" bios pc 129M 2 30 kvm
scenario "mem-4097M-over-hole" boot "$ISO" bios q35 4097M 2 30 kvm
scenario "mem-split-1G-below-4G" boot "$ISO" bios q35,max-ram-below-4g=1G 6G 2 30 kvm
has_uefi && scenario "mem-split-1G-below-4G-uefi" boot "$ISO" uefi q35,max-ram-below-4g=1G 6G 2 30 kvm
# 32 GiB, more than the CI host has: reserve=off lets the host back it lazily
# (the guest only touches what it uses), so this tests a big memory map.
# QEMU asks for transparent huge pages, so one guest write backs 2 MiB of
# host memory; the frame drain ktest writes at most 1 GiB + 256 MiB for that
# reason (kernel/src/mm/tests.rs). The limit holds that, plus QEMU itself,
# the firmware, the allocator's metadata (12 bytes per frame, 96 MiB) and
# up to 2 MiB per page-table and heap page the kernel uses, with room to
# spare; writing to all memory would need 32 GiB and fail it.
big=(-object memory-backend-ram,id=big,size=32G,reserve=off)
QEMU_MAX_RSS_MB=3072 scenario "mem-32G-large" boot "$ISO" bios q35,memory-backend=big 32G 4 30 kvm -- "${big[@]}"
has_uefi && QEMU_MAX_RSS_MB=3072 scenario "mem-32G-large-uefi" boot "$ISO" uefi q35,memory-backend=big 32G 4 30 kvm -- "${big[@]}"
dimms=(-object memory-backend-ram,id=d0,size=512M -device pc-dimm,memdev=d0
    -object memory-backend-ram,id=d1,size=256M -device pc-dimm,memdev=d1)
scenario "mem-extra-dimms" boot "$ISO" bios q35 1G,slots=4,maxmem=8G 2 30 kvm -- "${dimms[@]}"
has_uefi && scenario "mem-extra-dimms-uefi" boot "$ISO" uefi q35 1G,slots=4,maxmem=8G 2 30 kvm -- "${dimms[@]}"

# ---------------------------------------------------------------------------
# Firmware quirks.
# ---------------------------------------------------------------------------
# Without an HPET the PM timer is the reference, and the clock unless the
# TSC is invariant.
PMREF='^time: reference pm-timer \(io 0x[0-9a-f]+, 24-bit\); tsc [0-9.]+ MHz .*; clock (tsc|pm-timer); 0 warnings$'
scenario "fw-no-hpet" "boot:^acpi: .*, HPET none, .*; 0 warnings$ && $PMREF" "$ISO" bios q35,hpet=off 512M 2 30 kvm
has_uefi && scenario "fw-no-hpet-uefi" "boot:^acpi: XSDT .*, HPET none, .*; 0 warnings$ && $PMREF" "$ISO" uefi q35,hpet=off 512M 2 30 kvm
scenario "fw-no-hpet-pc" "boot:^acpi: .*, HPET none, .*; 0 warnings$ && $PMREF" "$ISO" bios pc,hpet=off 512M 2 30 kvm
scenario "fw-no-hpet-tcg-smp4" "boot:^acpi: .*, HPET none, .*; 0 warnings$ && $PMREF" "$ISO" bios q35,hpet=off 1G 4 40 tcg -- -cpu max
# No ACPI means no MADT: the local APIC and the 8259s are still set up,
# but no I/O APIC is known, which is the one warning.
# Without ACPI there is no HPET or PM timer either: the PIT's channel 2 is
# the reference. With a TSC that is not invariant there is then no good
# clock, which is the time warning.
# The second CPU's TSC was put in step; what follows says from where.
STEP_1='^cpus: 2 of 2 online; time-stamp counters in step within [0-9]+ ns; 1 warnings$ && ^cpus: warning: CPU 1 \(APIC ID 0x1\): its time-stamp counter was between -?[0-9]+ and -?[0-9]+ ticks ahead of'
NOACPI='^acpi: none \(no RSDP from the bootloader\)$ && ^apic: warning: no MADT: no I/O APIC routes, LINT pins masked$ && ^interrupts: on; 1 warnings$'
NOINV='^time: reference pit; tsc [0-9.]+ MHz .*, not invariant, .*; clock tsc \(not invariant\); 1 warnings$ && ^time: warning: the only clock is a TSC that is not invariant; time may drift with CPU power states$'
# ROADMAP 1c refines the TSC against the HPET or the PM timer only, so
# with the PIT as the reference it keeps its boot measurement, a warning.
REFPIT='^refine: none \(the reference is the pit\); 1 warnings$ && ^refine: warning: the TSC keeps its boot measurement \(\+/-[0-9.]+ ppm\): the refinement needs the HPET or the PM timer$'
# Nor is there anything to watch the TSC against, or fall back to.
REFPIT="$REFPIT"' && ^watchdog: none \(no hpet or pm timer to check the tsc against\); 1 warnings$ && ^watchdog: warning: the TSC is not watched for instability$'
# What a refinement that ran says (see the TCG scenarios below).
INV_ISO=build/optimal-ktest-tsc-invariant.iso
CLAIM_ISO=build/optimal-ktest-tsc-claim.iso
REFINED='^refine: tsc [0-9.]+ MHz \+/-[0-9.]+ ppm against the'
REFINED_OK='over [0-9]+ ms; (refined the boot measurement .* by [-+][0-9.]+ ppm|kept the boot measurement .*|confirmed CPUID.*); 0 warnings$'
CLAIMED='^tscfake: applied: invariant claim\+2000$ && ^time: reference .*; tsc [0-9.]+ MHz \(CPUID hypervisor leaf\), invariant, .*; clock tsc; 0 warnings$'
CLAIM_WRONG="over [0-9]+ ms; CPUID's [0-9.]+ MHz \\(hypervisor leaf\\) is wrong; using the measurement; 1 warnings\$ && ^refine: warning: CPUID's TSC frequency [0-9.]+ MHz \\(hypervisor leaf\\) is wrong: the TSC runs -(199|200)[0-9]\\.[0-9] ppm from it\$"
scenario "fw-no-acpi" "boot:$NOACPI && $NOINV && $REFPIT" "$ISO" bios pc,acpi=off 512M 1 30 kvm -- -cpu host,-invtsc
scenario "fw-no-acpi-tcg-qemu64" "boot:$NOACPI && $NOINV && $REFPIT" "$ISO" bios pc,acpi=off 512M 1 40 tcg -- -cpu qemu64
# Clocks. QEMU's HPET has 3 comparators unless told otherwise, and its ACPI
# HPET table always says 3: with more, the table and the hardware disagree
# and the kernel uses the hardware's count.
for n in 8 32; do
    scenario "time-hpet-$n-comparators" "boot:^time: reference hpet 100\.000000 MHz \(64-bit, $n comparators\); .*; 1 warnings$ && ^time: warning: the ACPI HPET table says 3 comparators, the HPET has $n; using $n$" "$ISO" bios q35 512M 2 30 kvm -- -global "hpet.timers=$n"
done
# Timer events follow the clock: TSC-deadline mode only when an invariant
# TSC is the clock, otherwise the LAPIC timer counting down at the rate
# measured against the clock's own counter.
scenario "time-no-invtsc" "boot:^time: reference hpet .*, not invariant, .*; clock hpet; 0 warnings$ && ^timer: lapic [0-9.]+ MHz .* against the hpet .*; events lapic one-shot; .*; 0 warnings$" "$ISO" bios q35 512M 2 30 kvm -- -cpu host,-invtsc
# The PM timer as the clock is a 24-bit counter that wraps every 4.7 s:
# only the timer's housekeeping keeps it extended, which a kernel test
# checks across two wraps.
scenario "time-pm-timer-clock" "boot:^time: reference pm-timer .*; clock pm-timer; 0 warnings$ && ^timer: lapic .* against the pm-timer .*; events lapic one-shot; .*; 0 warnings$" "$ISO" bios q35,hpet=off 512M 2 30 kvm -- -cpu host,-invtsc
# An invariant TSC is the clock. KVM can only offer it when the host has
# one (constant_tsc and nonstop_tsc).
if [ "$KVM" = yes ] && grep -qw constant_tsc /proc/cpuinfo && grep -qw nonstop_tsc /proc/cpuinfo; then
    scenario "time-invtsc" "boot:^time: reference hpet .*, invariant, TSC-deadline; clock tsc; 0 warnings$ && ^timer: lapic .* against the tsc .*; events tsc-deadline; .*; 0 warnings$ && $REFINED hpet $REFINED_OK" "$ISO" bios q35 512M 2 30 kvm -- -cpu host,+invtsc
    # The refinement against a 24-bit PM timer, which wraps twice in the
    # window: its wraps are counted from the TSC.
    scenario "time-invtsc-pm-reference" "boot:^time: reference pm-timer .*, invariant, .*; clock tsc; 0 warnings$ && $REFINED pm-timer $REFINED_OK" "$ISO" bios q35,hpet=off 512M 2 30 kvm -- -cpu host,+invtsc
    # A lying CPUID claim with TSC-deadline events: found and replaced,
    # and the deadline rate moves with the clock.
    scenario "time-claim-wrong-kvm" "boot:$CLAIMED && ^timer: .*; events tsc-deadline; .*; 0 warnings$ && $REFINED hpet $CLAIM_WRONG" "$CLAIM_ISO" bios q35 512M 2 40 kvm -- -cpu host,+invtsc
    # The same without TSC-deadline mode: one-shot, measured against the TSC.
    scenario "time-invtsc-no-deadline" "boot:^time: reference hpet .*, invariant, no TSC-deadline; clock tsc; 0 warnings$ && ^timer: lapic .* against the tsc .*; events lapic one-shot; .*; 0 warnings$" "$ISO" bios q35 512M 2 30 kvm -- -cpu host,+invtsc,-tsc-deadline
    scenario "time-invtsc-no-acpi" "boot:$NOACPI && ^time: reference pit; tsc .*, invariant, .*; clock tsc; 0 warnings$ && $REFPIT" "$ISO" bios pc,acpi=off 512M 1 30 kvm -- -cpu host,+invtsc
    # TSC-deadline erratum (optimal_time::errata): a Haswell (06-3C-03)
    # with the hypervisor bit hidden is judged like bare metal. At microcode
    # revision 21h, one below the fix (22h), the kernel must refuse the
    # mode and run one-shot; at 22h it must use it. (The revision is set
    # explicitly: QEMU 8.2 under KVM on the AMD runners reports 0 by
    # default, not the 1 its source suggests.)
    HSW=(-cpu host,+invtsc,vendor=GenuineIntel,family=6,model=60,stepping=3,-hypervisor)
    scenario "time-deadline-erratum-kvm" "boot:^time: .*, invariant, TSC-deadline off \(erratum\); clock tsc; 1 warnings$ && ^time: warning: TSC-deadline mode is off: family 0x6 model 0x3c stepping 3 has the TSC-deadline erratum .*, fixed in microcode 0x22 or later; this CPU runs microcode 0x21\. && ^timer: lapic .* against the tsc .*; events lapic one-shot; .*; 0 warnings$" "$ISO" bios q35 512M 2 30 kvm -- "${HSW[0]}" "${HSW[1]},ucode-rev=0x2100000000"
    scenario "time-deadline-erratum-fixed-kvm" "boot:^time: .*, invariant, TSC-deadline; clock tsc; 0 warnings$ && ^timer: lapic .* against the tsc .*; events tsc-deadline; .*; 0 warnings$" "$ISO" bios q35 512M 2 30 kvm -- "${HSW[0]}" "${HSW[1]},ucode-rev=0x2200000000"
    # IA32_TSC_ADJUST on the boot CPU (optimal_time::adjust): 0 is left
    # alone; firmware's -2^40 and 2^31 are set to 0 with a warning, before
    # the TSC is measured, and the TSC is still the clock; 2^31 - 1 is kept,
    # and the other CPU, whose firmware left 0, is put in step with it.
    ADJ_OK="^time: .*; clock tsc; 0 warnings$ && ^timer: .*; events tsc-deadline; .*; 0 warnings$"
    ADJ_RESET="^time: .*; clock tsc; 1 warnings$ && ^timer: .*; events tsc-deadline; .*; 0 warnings$ && ^refine: .*; 0 warnings$"
    scenario "time-tsc-adjust-zero-kvm" "boot:^tsc-adjust: boot CPU 0$ && $ADJ_OK" "$ISO" bios q35 512M 2 30 kvm -- -cpu host,+invtsc
    scenario "time-tsc-adjust-negative-kvm" "boot:^tscfake: applied: adjust-1099511627776$ && ^tsc-adjust: boot CPU -1099511627776 from firmware, set to 0$ && ^time: warning: firmware left IA32_TSC_ADJUST at -1099511627776 on the boot CPU, outside 0 to 2147483647; set to 0$ && $ADJ_RESET" build/optimal-ktest-tsc-adjust-neg.iso bios q35 512M 2 40 kvm -- -cpu host,+invtsc
    scenario "time-tsc-adjust-past-kvm" "boot:^tsc-adjust: boot CPU 2147483648 from firmware, set to 0$ && ^time: warning: firmware left IA32_TSC_ADJUST at 2147483648 on the boot CPU, .*; set to 0$ && $ADJ_RESET" build/optimal-ktest-tsc-adjust-past.iso bios q35 512M 2 40 kvm -- -cpu host,+invtsc
    scenario "time-tsc-adjust-kept-kvm" "boot:^tsc-adjust: boot CPU 2147483647 from firmware, kept$ && $ADJ_OK && $STEP_1 .*; put in step \(IA32_TSC_ADJUST 0 to 2147483647\)$" build/optimal-ktest-tsc-adjust-kept.iso bios q35 512M 2 40 kvm -- -cpu host,+invtsc
else
    echo "SKIP: time-invtsc (the host has no invariant TSC for KVM to offer)"
    skipped=$((skipped + 1))
fi
# The other CPU's TSC far from the boot CPU's (cpuskew=,
# kernel/src/cpus/fake.rs): put right with IA32_TSC_ADJUST, or, where that
# changes nothing, not the clock.
scenario "cpus-tsc-behind-tcg" "boot:$STEP_1 .*; put in step \(IA32_TSC_ADJUST -123456789 to 0\)$ && ^time: .*, invariant, .*; clock tsc; 0 warnings$" build/optimal-ktest-cpuskew.iso bios q35 512M 2 40 tcg -- -cpu max
scenario "cpus-tsc-stuck-ahead-tcg" "boot:^cpus: 2 of 2 online; time-stamp counters NOT in step; 1 warnings$ && ^cpus: warning: CPU 1 \(APIC ID 0x1\): its time-stamp counter is between [0-9]+ and [0-9]+ ticks ahead of the boot CPU's and stays so; the kernel does not keep time with it$ && ^time: .*, not in step on all CPUs, not invariant, .*; clock hpet; 1 warnings$ && ^time: warning: the CPUs' TSCs are not in step, so the TSC is not used as steady$" build/optimal-ktest-cpuskew-stuck.iso bios q35 512M 2 40 tcg -- -cpu max
# One CPU of four that never answers, that answers after it was given up, and
# that hangs while it sets itself up (cpufault=). The rest carry on.
cpu_left() { echo "boot:^cpus: 3 of 4 online.*; 1 warnings$ && ^cpus: warning: CPU $1 \(APIC ID 0x$1\) left out: $2$"; }
scenario "cpus-one-silent" "$(cpu_left 1 "it did not answer")" build/optimal-ktest-cpufault-silent.iso bios q35 512M 4 40 kvm
scenario "cpus-one-late" "$(cpu_left 2 "it answered but did not reach the kernel")" build/optimal-ktest-cpufault-late.iso bios q35 512M 4 40 kvm
scenario "cpus-one-late-tcg" "$(cpu_left 2 "it answered but did not reach the kernel")" build/optimal-ktest-cpufault-late.iso bios q35 512M 4 50 tcg
scenario "cpus-one-stuck" "$(cpu_left 3 "it did not finish setting itself up")" build/optimal-ktest-cpufault-stuck.iso bios q35 512M 4 50 kvm
# The 10 s refinement under TCG, where QEMU never sets the invariant-TSC
# bit although its TSC is the host's: tscfake=invariant
# (kernel/src/time/fake.rs) makes the TSC the clock, so the refinement
# runs against the HPET and against the 24-bit PM timer, with one-shot
# LAPIC events whose rate it carries across. Then a CPUID claim faked
# 2000 ppm off, which it must find wrong and replace before the tests
# run (they would fail on the wrong clock).
scenario "time-refine-tcg" "boot:^tscfake: applied: invariant$ && ^time: .*; clock tsc; 0 warnings$ && $REFINED hpet $REFINED_OK" "$INV_ISO" bios q35 512M 2 40 tcg -- -cpu max
scenario "time-refine-pm-reference-tcg" "boot:^time: reference pm-timer .*; clock tsc; 0 warnings$ && $REFINED pm-timer $REFINED_OK" "$INV_ISO" bios q35,hpet=off 512M 2 40 tcg -- -cpu max
scenario "time-claim-wrong-tcg" "boot:$CLAIMED && $REFINED hpet $CLAIM_WRONG" "$CLAIM_ISO" bios q35 512M 2 40 tcg -- -cpu max
scenario "time-claim-wrong-pm-reference-tcg" "boot:$CLAIMED && $REFINED pm-timer $CLAIM_WRONG" "$CLAIM_ISO" bios q35,hpet=off 512M 2 40 tcg -- -cpu max
# The clocksource watchdog (kernel/src/time/watchdog.rs) with the clock's
# TSC readings faked wrong from 3 s after it starts (kernel/src/time/
# fake.rs): 2000 ppm fast and 1500 ppm slow (caught by the 500 ppm rule
# over 10 checks) and 3 s back (caught at once), against the HPET and the
# 24-bit PM timer; the clock must fall back to that reference and the
# whole test suite then runs on it. 200 ppm fast is under the limit and
# must be left alone.
WD_ON='^watchdog: watching the tsc against the'
WD_FELL='; the clock is now the'
wd_warn() { echo "^watchdog: warning: the TSC is unstable, so the clock fell back to the $1\$"; }
WD_RATE='^watchdog: the tsc ran [-+][0-9]+\.[0-9] ppm from its frequency over 10 checks at [0-9]+ ms'
WD_BACK='^watchdog: the tsc went backwards by [0-9]+ ns at [0-9]+ ms'
WD_ONESHOT='events lapic one-shot; 1 warnings$'
scenario "time-watchdog-fast-tcg" "boot:^tscfake: applied: invariant skew\+2000$ && $WD_ON hpet every 1 s; 0 warnings$ && $WD_RATE$WD_FELL hpet, $WD_ONESHOT && $(wd_warn hpet)" build/optimal-ktest-tsc-fast.iso bios q35 512M 2 50 tcg -- -cpu max
scenario "time-watchdog-slow-pm-reference-tcg" "boot:^tscfake: applied: invariant skew-1500$ && $WD_ON pm-timer every 1 s; 0 warnings$ && $WD_RATE$WD_FELL pm-timer, $WD_ONESHOT && $(wd_warn pm-timer)" build/optimal-ktest-tsc-slow.iso bios q35,hpet=off 512M 2 50 tcg -- -cpu max
scenario "time-watchdog-back-tcg" "boot:^tscfake: applied: invariant back$ && $WD_ON hpet every 1 s; 0 warnings$ && $WD_BACK$WD_FELL hpet, $WD_ONESHOT && $(wd_warn hpet)" build/optimal-ktest-tsc-back.iso bios q35 512M 2 50 tcg -- -cpu max
scenario "time-watchdog-back-pm-reference-tcg" "boot:^tscfake: applied: invariant back$ && $WD_ON pm-timer every 1 s; 0 warnings$ && $WD_BACK$WD_FELL pm-timer, $WD_ONESHOT && $(wd_warn pm-timer)" build/optimal-ktest-tsc-back.iso bios q35,hpet=off 512M 2 50 tcg -- -cpu max
scenario "time-watchdog-drift-tcg" "boot:^tscfake: applied: invariant skew\+200$ && $WD_ON hpet every 1 s; 0 warnings$" build/optimal-ktest-tsc-drift.iso bios q35 512M 2 50 tcg -- -cpu max
# Under KVM with TSC-deadline events, which must become LAPIC one-shot
# ones when the TSC is dropped.
if [ "$KVM" = yes ] && grep -qw constant_tsc /proc/cpuinfo && grep -qw nonstop_tsc /proc/cpuinfo; then
    scenario "time-watchdog-fast-kvm" "boot:^timer: .*; events tsc-deadline; .*; 0 warnings$ && $WD_ON hpet every 1 s; 0 warnings$ && $WD_RATE$WD_FELL hpet, $WD_ONESHOT && $(wd_warn hpet)" build/optimal-ktest-tsc-fast.iso bios q35 512M 2 50 kvm -- -cpu host,+invtsc
    scenario "time-watchdog-back-kvm" "boot:^timer: .*; events tsc-deadline; .*; 0 warnings$ && $WD_ON hpet every 1 s; 0 warnings$ && $WD_BACK$WD_FELL hpet, $WD_ONESHOT && $(wd_warn hpet)" build/optimal-ktest-tsc-back.iso bios q35 512M 2 50 kvm -- -cpu host,+invtsc
else
    echo "SKIP: time-watchdog-*-kvm (the host has no invariant TSC for KVM to offer)"
    skipped=$((skipped + 1))
fi
# Timer events without the LAPIC timer (kernel/src/timer.rs): notimer=lapic
# rules both LAPIC modes out, as a machine whose LAPIC timer cannot be
# measured would, so events come from an HPET comparator by the first
# route that delivers (kernel/src/timer/hpet.rs): FSB (QEMU's msi=on), an
# edge on a free I/O APIC input (q35: GSI 16 and up), or legacy
# replacement on ISA IRQ 0 (QEMU's pc machine routes the HPET only to GSI
# 2, which is ISA IRQ 0's). With notimer=lapic,hpet, events come from PIT
# channel 0. The whole test suite then runs on them, forcing every other
# source this machine has in turn, the HPET by each of its routes.
NT_ISO=build/optimal-ktest-notimer-lapic.iso
NTH_ISO=build/optimal-ktest-notimer-lapic-hpet.iso
NTF_ISO=build/optimal-ktest-notimer-lapic-fsb.iso
NTFI_ISO=build/optimal-ktest-notimer-lapic-fsb-ioapic.iso
NTL_ISO=build/optimal-ktest-notimer-lapic-legacy.iso
HPET_EV='^timer: lapic skipped; hpet comparator [0-9]+ on GSI [0-9]+ [0-9.]+ MHz'
FSB_EV='^timer: lapic skipped; hpet comparator [0-9]+ by FSB to APIC 0 [0-9.]+ MHz'
LEG_EV='^timer: lapic skipped; hpet comparator 0 by legacy replacement on ISA IRQ 0 \(GSI 2\) [0-9.]+ MHz'
PIT_EV='^timer: lapic skipped; pit [0-9.]+ MHz \+/-[0-9.]+ ppm against the'
HPET_SELF=', the clock itself; notimer lapic; events hpet one-shot; .*; 0 warnings$'
self_skip() { echo ", the clock itself; notimer $1; events hpet one-shot; .*; 0 warnings\$"; }
MSI=(-global hpet.msi=on)
scenario "timer-hpet-events" "boot:$HPET_EV$HPET_SELF" "$NT_ISO" bios q35 512M 2 30 kvm
has_uefi && scenario "timer-hpet-events-uefi" "boot:$HPET_EV$HPET_SELF" "$NT_ISO" uefi q35 512M 2 30 kvm
scenario "timer-hpet-events-tcg-smp4" "boot:$HPET_EV$HPET_SELF" "$NT_ISO" bios q35 1G 4 40 tcg -- -cpu max
# FSB delivery, on q35 and on pc (whose comparators reach no free input).
scenario "timer-hpet-fsb-events" "boot:$FSB_EV$HPET_SELF" "$NT_ISO" bios q35 512M 2 30 kvm -- "${MSI[@]}"
has_uefi && scenario "timer-hpet-fsb-events-uefi" "boot:$FSB_EV$HPET_SELF" "$NT_ISO" uefi q35 512M 2 30 kvm -- "${MSI[@]}"
scenario "timer-hpet-fsb-events-tcg-smp4" "boot:$FSB_EV$HPET_SELF" "$NT_ISO" bios q35 1G 4 40 tcg -- -cpu max "${MSI[@]}"
scenario "timer-hpet-fsb-events-pc" "boot:$FSB_EV$HPET_SELF" "$NT_ISO" bios pc 512M 2 30 kvm -- "${MSI[@]}"
# FSB offered but ruled out: the I/O APIC input.
scenario "timer-hpet-ioapic-events-msi" "boot:$HPET_EV$(self_skip lapic,hpet-fsb)" "$NTF_ISO" bios q35 512M 2 30 kvm -- "${MSI[@]}"
# Legacy replacement: on pc, where nothing else reaches the CPU, and on
# q35 with the other two ruled out.
scenario "timer-hpet-legacy-events-pc" "boot:$LEG_EV$HPET_SELF" "$NT_ISO" bios pc 512M 2 30 kvm
scenario "timer-hpet-legacy-events-pc-tcg" "boot:$LEG_EV$HPET_SELF" "$NT_ISO" bios pc 512M 2 40 tcg -- -cpu max
has_uefi && scenario "timer-hpet-legacy-events-pc-uefi" "boot:$LEG_EV$HPET_SELF" "$NT_ISO" uefi pc 512M 2 30 kvm
scenario "timer-hpet-legacy-events-q35" "boot:$LEG_EV$(self_skip lapic,hpet-fsb,hpet-ioapic)" "$NTFI_ISO" bios q35 512M 2 30 kvm -- "${MSI[@]}"
scenario "timer-pit-events" "boot:$PIT_EV hpet .*; notimer lapic,hpet; events pit one-shot; .*; 0 warnings$" "$NTH_ISO" bios q35 512M 2 30 kvm
scenario "timer-pit-events-tcg" "boot:$PIT_EV hpet .*; notimer lapic,hpet; events pit one-shot; .*; 0 warnings$" "$NTH_ISO" bios q35 512M 2 40 tcg -- -cpu max
# No HPET at all: the PIT, against the 24-bit PM timer as the clock, which
# only the PIT's events (at most 54.9 ms apart) keep extended.
scenario "timer-pit-events-pm-clock" "boot:^time: reference pm-timer .*; clock pm-timer; 0 warnings$ && $PIT_EV pm-timer .*; notimer lapic; events pit one-shot; .*; 0 warnings$" "$NT_ISO" bios q35,hpet=off 512M 2 30 kvm -- -cpu host,-invtsc
# pc with legacy replacement ruled out: no route left, so the PIT, and
# boot says why.
scenario "timer-pit-events-pc" "boot:$PIT_EV hpet .*; notimer lapic,hpet-legacy; events pit one-shot; .*; 1 warnings$ && ^timer: warning: no HPET timer events: no free comparator has FSB delivery, no free comparator reaches a free I/O APIC input, legacy replacement ruled out \(routes 0x00000004 0x00000004 0x00000004\)$" "$NTL_ISO" bios pc 512M 2 30 kvm
# With a TSC clock the HPET's rate is measured against it, the 10 s
# refinement moves it with the clock, and when the TSC is faked 2000 ppm
# fast the watchdog falls back to the HPET as the clock, carrying the
# HPET's rate across (the events stay on the HPET).
HPET_TSC=' \+/-[0-9.]+ ppm against the tsc over [0-9]+ ms; notimer lapic; events hpet one-shot; .*; 0 warnings$'
scenario "timer-hpet-events-refine-tcg" "boot:^tscfake: applied: invariant$ && $HPET_EV$HPET_TSC && $REFINED hpet $REFINED_OK" build/optimal-ktest-tsc-invariant-notimer-lapic.iso bios q35 512M 2 40 tcg -- -cpu max
scenario "timer-hpet-events-watchdog-tcg" "boot:^tscfake: applied: invariant skew\+2000$ && $HPET_EV$HPET_TSC && $WD_ON hpet every 1 s; 0 warnings$ && $WD_RATE$WD_FELL hpet, events hpet one-shot; 1 warnings$ && $(wd_warn hpet)" build/optimal-ktest-tsc-fast-notimer-lapic.iso bios q35 512M 2 50 tcg -- -cpu max
if [ "$KVM" = yes ] && grep -qw constant_tsc /proc/cpuinfo && grep -qw nonstop_tsc /proc/cpuinfo; then
    scenario "timer-hpet-events-invtsc" "boot:^time: .*, invariant, .*; clock tsc; 0 warnings$ && $HPET_EV$HPET_TSC && $REFINED hpet $REFINED_OK" "$NT_ISO" bios q35 512M 2 30 kvm -- -cpu host,+invtsc
else
    echo "SKIP: timer-hpet-events-invtsc (the host has no invariant TSC for KVM to offer)"
    skipped=$((skipped + 1))
fi
# Timer skew: four slow emulated CPUs taking host time from each other
# while the boot CPU calibrates.
scenario "time-tcg-smp4-skew" boot "$ISO" bios q35 1G 4 40 tcg -- -cpu max
scenario "fw-pc-no-smbus-no-sata" boot "$ISO" bios pc,smbus=off,sata=off 256M 1 30 kvm
# Quirky ACPI tables, added with -acpitable (scripts/acpi-quirk-tables.py).
# A second MADT full of junk, plus tables with unknown signatures: the first
# MADT is used, the duplicate is reported, the unknown ones are listed.
dup=(-acpitable "file=$AQ/madt-dup.bin" -acpitable "file=$AQ/odd-0.bin"
    -acpitable "file=$AQ/odd-1.bin" -acpitable "file=$AQ/odd-2.bin")
dup_expect='boot:^acpi: .* tables \[FACP APIC .*APIC OPTQ ZZZZ \?\?\?\? (BGRT )?DSDT\]; 2 CPUs \(0 off, 0 hot-add, 0 x2APIC\), 1 I/O APIC, 5 overrides, .*; 1 warnings$ && ^acpi: warning: 2 APIC tables listed; using the first$'
scenario "acpi-dup-madt-odd-tables" "$dup_expect" "$ISO" bios q35 512M 2 30 kvm -- "${dup[@]}"
has_uefi && scenario "acpi-dup-madt-odd-tables-uefi" "$dup_expect" "$ISO" uefi q35 512M 2 30 kvm -- "${dup[@]}"
# A long root table: 40 more SSDTs.
many=()
for i in $(seq 0 39); do many+=(-acpitable "file=$AQ/ssdt-$i.bin"); done
scenario "acpi-46-tables" "boot:^acpi: RSDT rev 0, 46 tables .*; 0 warnings$" "$ISO" bios q35 512M 2 30 kvm -- "${many[@]}"
has_uefi && scenario "acpi-47-tables-uefi" "boot:^acpi: XSDT rev 2, 47 tables .*; 0 warnings$" "$ISO" uefi q35 512M 2 30 kvm -- "${many[@]}"
# A 64 KiB table (QEMU's limit): 16 pages through the read window on
# SeaBIOS, and 64 KiB more ACPI reclaimable memory to give back on OVMF
# (72 KiB without it).
big_ssdt=(-acpitable "file=$AQ/ssdt-big.bin")
scenario "acpi-64K-table" "boot:^acpi: RSDT .* SSDT DSDT\]; .*; 0 warnings$" "$ISO" bios q35 512M 2 30 kvm -- "${big_ssdt[@]}"
has_uefi && scenario "acpi-64K-table-uefi" "boot:^acpi: XSDT .* SSDT BGRT DSDT\]; .*; (1[3-9][0-9]|[2-9][0-9]{2}) KiB reclaimed; 0 warnings$" "$ISO" uefi q35 512M 2 30 kvm -- "${big_ssdt[@]}"

# Broken ACPI tables, made in RAM by the firmware-quirk injector after
# ExitBootServices (so no firmware code can repair them), UEFI only. QEMU
# builds the tables and OVMF installs them, so every OVMF build lays them
# out the same way. A run passes only if the injector reports every word
# applied, the kernel's test suite passes in full, and the kernel prints
# exactly the expected summary and warnings.
QUIRK_EFI="${QUIRK_EFI:-bootloader/target/x86_64-unknown-uefi/release/optimal-boot-quirk.efi}"
QDIR=build/quirk-images
mkdir -p "$QDIR"
# quirk_img <name> <words...>: builds $QDIR/<name>.img (the ktest kernel).
quirk_img() {
    local name="$1"
    shift
    QUIRK_EFI="$QUIRK_EFI" scripts/quirk-image.sh build/optimal-kernel-ktest "$QDIR/$name.img" "$@"
}
# What every injector run must print: every word applied, none missed.
quirk_lines() { echo "^OPTIMAL-QUIRK: applied: $*\$ && ^OPTIMAL-QUIRK: not applied:\$"; }
X='^acpi: XSDT rev 2, '
W='^acpi: warning: '
# The ACPI words, each on its own, each with the one warning it must cause.
# word | CPUs | expected lines (after the injector's own)
ACPI_CASES=(
    "acpi-madt-checksum|2|${X}.*; 1 warnings\$ && ${W}APIC checksum wrong \(used anyway\)\$"
    "acpi-fadt-checksum|2|${X}.*; 1 warnings\$ && ${W}FACP checksum wrong \(used anyway\)\$"
    "acpi-xsdt-signature|2|^acpi: RSDT rev 2, .*; 1 warnings\$ && ${W}XSDT unusable; using the RSDT\$"
    "acpi-rsdp-checksum|2|^acpi: RSDT rev 2, .*; 1 warnings\$ && ${W}RSDP extended part unusable \(length or checksum\); using the RSDT\$"
    "acpi-madt-junk|4|${X}.*; 2 CPUs \(0 off, 0 hot-add, 0 x2APIC\), 1 I/O APIC, 5 overrides, 0 LAPIC NMI, .*; 2 warnings\$ && ${W}MADT: 2 entries skipped \(short, duplicate or invalid\)\$ && ${W}MADT entry list truncated\$"
    "acpi-hpet-misaligned|2|${X}.*, HPET none, .*; 1 warnings\$ && ${W}HPET table unusable: BadField\$"
    "acpi-dsdt-clash|2|${X}.* DSDT\]; .*; 1 warnings\$ && ${W}FADT DSDT and X_DSDT disagree; using X_DSDT\$"
    "acpi-dsdt-in-ecam|2|${X}[0-9]+ tables \[FACP APIC HPET MCFG WAET( BGRT)?\]; .*; 1 warnings\$ && ${W}DSDT at 0x[0-9a-f]+ is in PCI configuration space \(MCFG\); refused\$"
)
# Everything at once, two ways (the RSDT fallback and the DSDT edit each
# have two words that would hide each other).
ALL1="acpi-madt-junk acpi-hpet-misaligned acpi-dsdt-clash acpi-madt-checksum acpi-fadt-checksum acpi-xsdt-signature"
ALL1_EXPECT="^acpi: RSDT rev 2, .* DSDT\]; 2 CPUs \(0 off, 0 hot-add, 0 x2APIC\), 1 I/O APIC, 5 overrides, 0 LAPIC NMI, HPET none, .*; 7 warnings\$ && ${W}XSDT unusable; using the RSDT\$ && ${W}APIC checksum wrong \(used anyway\)\$ && ${W}FACP checksum wrong \(used anyway\)\$ && ${W}FADT DSDT and X_DSDT disagree; using X_DSDT\$ && ${W}MADT: 2 entries skipped \(short, duplicate or invalid\)\$ && ${W}MADT entry list truncated\$ && ${W}HPET table unusable: BadField\$"
ALL2="acpi-madt-junk acpi-hpet-misaligned acpi-dsdt-in-ecam acpi-madt-checksum acpi-fadt-checksum acpi-rsdp-checksum"
ALL2_EXPECT="^acpi: RSDT rev 2, [0-9]+ tables \[FACP APIC HPET MCFG WAET( BGRT)?\]; 2 CPUs \(0 off, 0 hot-add, 0 x2APIC\), 1 I/O APIC, 5 overrides, 0 LAPIC NMI, HPET none, .*; 7 warnings\$ && ${W}RSDP extended part unusable \(length or checksum\); using the RSDT\$ && ${W}APIC checksum wrong \(used anyway\)\$ && ${W}FACP checksum wrong \(used anyway\)\$ && ${W}DSDT at 0x[0-9a-f]+ is in PCI configuration space \(MCFG\); refused\$ && ${W}MADT: 2 entries skipped \(short, duplicate or invalid\)\$ && ${W}MADT entry list truncated\$ && ${W}HPET table unusable: BadField\$"
if has_uefi && [ ! -f "$QUIRK_EFI" ]; then
    # Never a quiet skip: CI builds the injector, so a missing one is a
    # broken job, not a weaker test.
    echo "FAIL: broken-ACPI scenarios ($QUIRK_EFI not built)"
    fail=$((fail + 1))
    failed+=("acpi-ram-*: injector not built")
elif has_uefi; then
    for c in "${ACPI_CASES[@]}"; do
        IFS='|' read -r word cpus expect <<<"$c"
        name="acpi-ram-${word#acpi-}"
        quirk_img "$name" "$word"
        scenario "$name" "boot:$(quirk_lines "$word") && $expect" "$QDIR/$name.img" uefi q35 512M "$cpus" 30 kvm
    done
    # shellcheck disable=SC2086 # one word per argument
    quirk_img acpi-ram-all-1 $ALL1
    # shellcheck disable=SC2086
    quirk_img acpi-ram-all-2 $ALL2
    scenario "acpi-ram-all-1" "boot:$(quirk_lines "$ALL1") && $ALL1_EXPECT" "$QDIR/acpi-ram-all-1.img" uefi q35 512M 4 30 kvm
    scenario "acpi-ram-all-2" "boot:$(quirk_lines "$ALL2") && $ALL2_EXPECT" "$QDIR/acpi-ram-all-2.img" uefi q35 512M 4 30 kvm
    # The same on an emulated CPU, which also makes the firmware slow.
    scenario "acpi-ram-all-1-tcg" "boot:$(quirk_lines "$ALL1") && $ALL1_EXPECT" "$QDIR/acpi-ram-all-1.img" uefi q35 512M 4 40 tcg -- -cpu qemu64
fi

# Other OVMF builds (older and newer edk2), fetched by scripts/fetch-firmware.sh.
for code in build/firmware/*/OVMF_CODE*.fd; do
    [ -f "$code" ] || continue
    ver="$(basename "$(dirname "$code")")"
    case "$ver" in
        edk2-2022.11-debian12)
            # Evidence (CI, 2026-11-21): with KVM and `-cpu host` this build
            # crashes in its own 32-bit PEI phase (CR0=0x33, EFER=0, EIP=0x1369,
            # wild addresses) before any bootloader runs, on every attempt,
            # while the same firmware and ISO pass under TCG. So it is a
            # firmware/host-CPU incompatibility, not ours: under KVM it runs
            # with a plain qemu64 CPU model instead.
            scenario "fw-ovmf-$ver-kvm-qemu64" boot "$ISO" "ovmf=$code" q35 512M 2 30 kvm -- -cpu qemu64 ;;
        *)
            scenario "fw-ovmf-$ver" boot "$ISO" "ovmf=$code" q35 512M 2 30 kvm ;;
    esac
    # Same firmware on an emulated CPU (different CPUID, no KVM): firmware
    # bugs often depend on exactly what the CPU reports.
    scenario "fw-ovmf-$ver-tcg-qemu64" boot "$ISO" "ovmf=$code" q35 512M 2 40 tcg -- -cpu qemu64
    # Every ACPI break at once, under this firmware's own RSDP and XSDT.
    if [ -f "$QDIR/acpi-ram-all-1.img" ]; then
        scenario "fw-ovmf-$ver-acpi-ram-all-1" "boot:$(quirk_lines "$ALL1") && $ALL1_EXPECT" "$QDIR/acpi-ram-all-1.img" "ovmf=$code" q35 512M 4 40 tcg -- -cpu qemu64
    fi
done

# ---------------------------------------------------------------------------
# Interrupt controllers left dirty.
# ---------------------------------------------------------------------------
# Limine masks the 8259s and the I/O APIC's fixed-delivery pins on its way
# to the kernel (its protocol promises it), so the injector's pic and
# ioapic words never reach the kernel, and Limine itself triple-faults on
# the ExtINT and NMI pins the ioapic word leaves live (seen under QEMU 8.2
# with OVMF, 2026-11-26). So the test kernel dirties them itself, after Limine
# (irqdirt=, kernel/src/irq/dirt.rs): 8259s on the BIOS vectors and
# unmasked, every I/O APIC pin live, the local APIC's LVTs live with TPR
# 0x20. The kernel must report exactly that, clean it all up, and pass
# its interrupt tests (the PIT must still arrive only on its I/O APIC
# route, never through an 8259).
DIRT_ISO=build/optimal-ktest-irqdirt.iso
dirt='^irqdirt: applied: pic ioapic lapic; PIC masks 0x00/0x00; 24 I/O APIC pins unmasked; [4-7] LVTs unmasked, TPR 0x20;$ && ^apic: firmware left: local APIC xAPIC, software enabled, TPR 0x20, [4-7] LVTs unmasked, 0 in service; PIC masks 0x00/0x00; I/O APIC pins unmasked 24/24$ && ^pic: 8259s remapped to 0x20/0x28 and masked$ && ^ioapic: ISA IRQs: 15 routed; moved 0>2; level 5 9 10 11; active low none; 0 NMI pins$'
scenario "irq-dirty-bios" "boot:$dirt" "$DIRT_ISO" bios q35 512M 2 30 kvm
has_uefi && scenario "irq-dirty-uefi" "boot:$dirt" "$DIRT_ISO" uefi q35 512M 2 30 kvm
scenario "irq-dirty-tcg-qemu64" "boot:$dirt" "$DIRT_ISO" bios q35 512M 2 40 tcg -- -cpu qemu64
scenario "irq-dirty-tcg-smp4-max" "boot:$dirt" "$DIRT_ISO" bios q35 1G 4 40 tcg -- -cpu max
scenario "irq-dirty-pc" "boot:$dirt" "$DIRT_ISO" bios pc 256M 1 30 kvm
# Which mode the local APIC ends in: x2APIC whenever the CPU has it...
scenario "apic-x2apic-host-cpu" "boot:^apic: x2APIC \(CPU supports it\), id 0, " "$ISO" bios q35 512M 2 30 kvm
# ...xAPIC when it does not...
scenario "apic-xapic-tcg-qemu64" "boot:^apic: xAPIC \(CPU has no x2APIC\), id 0, " "$ISO" bios q35 512M 2 40 tcg -- -cpu qemu64
# ...and xAPIC when the DMAR table opts out (an Intel IOMMU with interrupt
# remapping but without extended interrupt mode).
scenario "apic-dmar-x2apic-opt-out" "boot:^acpi: .* tables \[.*DMAR.*\]; .*; 0 warnings$ && ^apic: xAPIC \(firmware opted out of x2APIC \(DMAR\)\), " "$ISO" bios q35 512M 2 30 kvm -- -acpitable "file=$AQ/dmar-x2apic-opt-out.bin"
# A CPU with no local APIC at all: everything masked, interrupts stay off.
scenario "apic-none-tcg" "boot:^apic: firmware left: local APIC disabled; PIC masks 0xff/0xff; I/O APIC pins unmasked 0/24$ && ^interrupts: off \(the CPU has no local APIC \(IA32_APIC_BASE 0x100\)\); 0 warnings$ && ^timer: lapic unknown; events none; .*; 1 warnings$ && ^timer: warning: the local APIC is not in use, so there are no timer events$" "$ISO" bios q35 512M 1 40 tcg -- -cpu qemu64,-apic
# Level-triggered lines and stuck Remote IRRs (1c3c). The test suite
# drives an HPET comparator as a level device on a free I/O APIC input
# (kernel/src/irq/level/tests.rs), makes its Remote IRR stick by moving
# the entry's vector while the interrupt is in service, and checks the
# kernel clears it. Which method clears it depends on the I/O APIC:
# QEMU's own is version 0x20, with an EOI register...
EOI_BC='^eoi: broadcast \(the local APIC cannot suppress broadcasts\); a stuck Remote IRR is cleared by I/O APIC 0: '
LEVEL16='^level: hpet comparator 2 on GSI 16 \(I/O APIC 0 pin 16\): 26 interrupts, '
scenario "irq-level-eoi-register-tcg" "boot:${EOI_BC}the EOI register$ && ${LEVEL16}broadcast EOI$" "$ISO" bios q35 512M 2 40 tcg -- -cpu max
# ...made version 0x11 (the 82093AA's) it has none, so the trigger toggle
# (mask, edge, level) must do it...
scenario "irq-level-old-ioapic-tcg" "boot:${EOI_BC}the trigger toggle$ && ${LEVEL16}broadcast EOI$" "$ISO" bios q35 512M 2 40 tcg -- -cpu max -global ioapic.version=0x11
if [ "$KVM" = yes ]; then
    # ...and KVM's in-kernel I/O APIC is version 0x11 too.
    scenario "irq-level-kvm-in-kernel-ioapic" "boot:^eoi: broadcast \(.*\); a stuck Remote IRR is cleared by I/O APIC 0: the trigger toggle$ && ${LEVEL16}broadcast EOI$" "$ISO" bios q35 512M 2 30 kvm
    # With the I/O APIC in QEMU (split irqchip), KVM's x2APIC offers EOI
    # broadcast suppression (version register bit 24), so the kernel goes
    # directed: SVR bit 12 set, the vector written to the I/O APIC's EOI
    # register. KVM releases before the 2025 suppress-EOI-broadcast work still
    # broadcast as well, so this proves the directed path is set up and works
    # alongside a broadcast, not that the broadcast is suppressed.
    scenario "irq-level-kvm-split-directed" "boot:^apic: x2APIC .* && ^eoi: directed \(the local APIC suppresses broadcasts and every I/O APIC has an EOI register\); a stuck Remote IRR is cleared by I/O APIC 0: the EOI register$ && ${LEVEL16}directed EOI$" "$ISO" bios q35,kernel-irqchip=split 512M 2 30 kvm
else
    echo "SKIP: irq-level-kvm-* (no KVM on this host)"
    skipped=$((skipped + 1))
fi
# QEMU's pc machine lets the HPET reach only GSI 2, which ISA IRQ 0 owns:
# the device search must say there is nothing free (and the claim of GSI 2
# is refused in the suite). Given GSIs 16 to 23 as well, it runs there.
scenario "irq-level-pc-no-free-input" "boot:^ktest: HPET route capability 0x00000004; 0 free inputs$" "$ISO" bios pc 256M 1 40 tcg -- -cpu max
scenario "irq-level-pc-hpet-intcap" "boot:^ktest: HPET route capability 0x00ff0004; 8 free inputs$ && ${LEVEL16}broadcast EOI$" "$ISO" bios pc 256M 1 30 kvm -- -global hpet.hpet-intcap=0xff0004
# Local APIC states from the firmware-quirk injector (applied after
# ExitBootServices; Limine leaves the local APIC as it finds it).
if has_uefi && [ -f "$QUIRK_EFI" ]; then
    quirk_img apic-lapic lapic
    quirk_img apic-x2apic x2apic
    quirk_img apic-x2apic-lapic x2apic lapic
    quirk_img apic-off apic-off
    scenario "apic-quirk-lapic" "boot:$(quirk_lines lapic) && ^apic: firmware left: local APIC xAPIC, software enabled, TPR 0x20, [4-7] LVTs unmasked, 0 in service; " "$QDIR/apic-lapic.img" uefi q35 512M 2 30 kvm
    scenario "apic-quirk-lapic-tcg" "boot:$(quirk_lines lapic) && ^apic: firmware left: local APIC xAPIC, software enabled, TPR 0x20, 6 LVTs unmasked, 0 in service; " "$QDIR/apic-lapic.img" uefi q35 512M 2 40 tcg -- -cpu qemu64
    scenario "apic-quirk-x2apic" "boot:$(quirk_lines x2apic) && ^apic: firmware left: local APIC x2APIC, software enabled, TPR 0x0, && ^apic: x2APIC \(firmware left it on\), " "$QDIR/apic-x2apic.img" uefi q35 512M 2 30 kvm
    scenario "apic-quirk-x2apic-lapic" "boot:$(quirk_lines lapic x2apic) && ^apic: firmware left: local APIC x2APIC, software enabled, TPR 0x20, [4-7] LVTs unmasked, 0 in service; && ^apic: x2APIC \(firmware left it on\), " "$QDIR/apic-x2apic-lapic.img" uefi q35 512M 2 30 kvm
    # Re-enabling a globally disabled local APIC works under KVM, as on
    # current CPUs; QEMU's emulated APIC only re-enables on reset, as on
    # some older ones, and then interrupts must stay off cleanly.
    scenario "apic-quirk-off" "boot:$(quirk_lines apic-off) && ^apic: firmware left: local APIC disabled; && ^apic: x2APIC \(CPU supports it\), && ^apic: warning: firmware left the local APIC disabled; switched it back on$ && ^interrupts: on; 1 warnings$" "$QDIR/apic-off.img" uefi q35 512M 2 30 kvm
    scenario "apic-quirk-off-tcg" "boot:$(quirk_lines apic-off) && ^apic: firmware left: local APIC disabled; && ^interrupts: off \(the local APIC is disabled and would not switch back on \(IA32_APIC_BASE 0xfee00100\)\); 0 warnings$ && ^timer: lapic unknown; events none; .*; 1 warnings$ && ^timer: warning: the local APIC is not in use, so there are no timer events$" "$QDIR/apic-off.img" uefi q35 512M 2 40 tcg -- -cpu qemu64
fi

# ---------------------------------------------------------------------------
# The shipped image changed after it was built (scripts/build-iso.sh). BIOS
# checks nothing before Limine, but Limine still refuses what isn't its own.
# ---------------------------------------------------------------------------
# Its limine.conf is what turns the serial port on, so on BIOS the refusal of
# another one is read off the screen, once the time is up.
scenario "image-edited-config-bios" "refuse:CHECKSUM MISMATCH FOR CONFIG FILE" build/optimal-edited-config.iso bios q35 512M 2 10 kvm
scenario "image-edited-kernel-bios" "refuse:hash for URI" build/optimal-edited-kernel.iso bios q35 512M 2 30 kvm
has_uefi && scenario "image-edited-config-uefi" "refuse:CHECKSUM MISMATCH FOR CONFIG FILE" build/optimal-edited-config.iso uefi q35 512M 2 30 kvm
has_uefi && scenario "image-edited-kernel-uefi" "refuse:hash for URI" build/optimal-edited-kernel.iso uefi q35 512M 2 30 kvm

# ---------------------------------------------------------------------------
# Secure Boot (images from scripts/secureboot.sh).
# ---------------------------------------------------------------------------
if has_uefi && [ -f build/sb/VARS.fd ]; then
    scenario "sb-signed-chain" boot build/sb/sb-signed.iso uefi-sb q35 512M 2 30 kvm
    scenario "sb-unsigned-bootloader" "refuse:Access Denied" build/sb/sb-unsigned.iso uefi-sb q35 512M 2 30 kvm
    scenario "sb-wrong-signing-key" "refuse:Access Denied" build/sb/sb-wrong-key.iso uefi-sb q35 512M 2 30 kvm
    scenario "sb-tampered-kernel" "refuse:hash for URI" build/sb/sb-tampered-kernel.iso uefi-sb q35 512M 2 30 kvm
    scenario "sb-tampered-config" "refuse:CHECKSUM MISMATCH FOR CONFIG FILE" build/sb/sb-tampered-config.iso uefi-sb q35 512M 2 30 kvm
    # An old signed image is good until its hash is in dbx, and that entry
    # touches no other image.
    scenario "sb-old-image" boot build/sb/sb-old.iso uefi-sb q35 512M 2 30 kvm
    scenario "sb-old-image-in-dbx" "refuse:Access Denied" build/sb/sb-old.iso uefi-sb-dbx q35 512M 2 30 kvm
    scenario "sb-signed-chain-with-dbx" boot build/sb/sb-signed.iso uefi-sb-dbx q35 512M 2 30 kvm
fi

# ---------------------------------------------------------------------------
# A host fighting us for CPU.
# ---------------------------------------------------------------------------
# PCI topologies (step 1c4a). Root ports, a switch (upstream port and two
# downstream ports), a PCI Express to PCI bridge with two conventional
# devices, and a PCI expander (pxb-pcie) whose root bus 128 no bridge leads
# to: every function must be found once, each bridge's bus range followed,
# with nothing to warn about. 9 functions on bus 0 (the 6 q35 always has,
# 2 root ports, the expander's host bridge), the switch's 3 ports and its
# e1000e, the bridge and its 2 e1000s, and the expander's root port and
# virtio NIC: 18 functions, 7 bridges.
PCI_TOPO=(-device pcie-root-port,id=rp1,bus=pcie.0,chassis=1,slot=1
    -device x3130-upstream,id=up,bus=rp1
    -device xio3130-downstream,id=dn1,bus=up,chassis=2,slot=1
    -device xio3130-downstream,id=dn2,bus=up,chassis=5,slot=2
    -device e1000e,bus=dn1
    -device pcie-root-port,id=rp2,chassis=3,slot=2
    -device pcie-pci-bridge,id=pb,bus=rp2
    -device e1000,bus=pb,addr=3 -device e1000,bus=pb,addr=5
    -device pxb-pcie,id=pxb,bus_nr=128,bus=pcie.0
    -device pcie-root-port,id=rp3,bus=pxb,chassis=4,slot=3
    -device virtio-net-pci,bus=rp3)
PCI_TOPO_EXPECT="boot:^acpi: .*; 0 warnings\$ && ^pci: ecam, segment 0 buses 0-255 at 0x[0-9a-f]+; 18 functions, 7 bridges; 0 warnings\$ && ^pci 0000:81:00.0 1af4:1041 "
scenario "pci-topology" "$PCI_TOPO_EXPECT" "$ISO" bios q35 512M 2 30 kvm -- "${PCI_TOPO[@]}"
has_uefi && scenario "pci-topology-uefi" "$PCI_TOPO_EXPECT" "$ISO" uefi q35 512M 2 30 kvm -- "${PCI_TOPO[@]}"
# No MCFG (the pc machine): the legacy ports, with its 6 default functions.
scenario "pci-pc-legacy-ports" "boot:^acpi: .*; 0 warnings\$ && ^pci: legacy ports \(no usable MCFG\), segment 0 buses 0-255; 6 functions, 0 bridges; 0 warnings\$" "$ISO" bios pc 512M 2 30 kvm
# IOMMUs (step 1c4b): QEMU's Intel unit, plain and with every option the
# kernel will have to handle (x2APIC interrupt destinations, scalable mode,
# 48-bit tables, caching mode), and its AMD unit, each covering every
# function and the I/O APIC, alone and on the PCI topology above. KVM must
# leave the I/O APIC to QEMU (kernel-irqchip=split) for interrupt remapping,
# and QEMU offers x2APIC destinations (eim) only under KVM.
IOMMU_OK='0 reserved ranges, 0 scopes for absent devices; 0 warnings'
UNITS_ON='^iommu: blocking DMA with 1 of 1 units; 0 devices reach memory reserved for them; 0 warnings$'
# Then interrupts go through it: the 15 ISA lines' pins and nothing else.
REMAPS='^iommu: remapping interrupts with 1 of 1 units; 15 I/O APIC pins let through; (8|32)-bit APIC IDs$'
intel() { echo "boot:^acpi: .* DMAR .*; 0 warnings\$ && ^iommu 0: at 0xfed90000, segment 0, $1 functions; $2; firmware left translation off, interrupt remapping off, protected memory off\$ && ^iommu: vt-d, 1 units; cover $1 of $1 functions, 1 of 1 I/O APICs, 0 HPETs; $IOMMU_OK\$ && $REMAPS && ${3:-$UNITS_ON}"; }
amd() { echo "boot:^acpi: .* IVRS .*; 0 warnings\$ && ^iommu 0: at 0xfed80000, segment 0, $1 functions; .*; firmware left it off\$ && ^iommu: amd-vi, 1 units; cover $1 of $1 functions, 1 of 1 I/O APICs, 0 HPETs; $IOMMU_OK\$ && $REMAPS && ${2:-$UNITS_ON} && ^dma: 0000:[0-9a-f:.]+ left on: it is an IOMMU\$ && ^dma: .*; left on: 1 functions, 0 bridges above them, 0 exposed; 0 warnings\$"; }
dma_line() { echo "^iommu: 0000:[0-9a-f:.]+ $1\$"; }
Q35_SPLIT=q35,kernel-irqchip=split
VTD_PLAIN='version 1\.0, 39-bit addresses, 3 levels, legacy mode, interrupt remapping yes \(x2APIC no\), queued invalidation yes, coherent no, caching mode no'
VTD_ALL='version [0-9.]+, 48-bit addresses, 3/4 levels, scalable mode, interrupt remapping yes \(x2APIC yes\), queued invalidation yes, coherent (yes|no), caching mode yes'
scenario "iommu-intel" "$(intel 6 "$VTD_PLAIN")" "$ISO" bios "$Q35_SPLIT" 512M 2 30 kvm -- -device intel-iommu,intremap=on,eim=off
scenario "iommu-intel-all" "$(intel 6 "$VTD_ALL")" "$ISO" bios "$Q35_SPLIT" 512M 2 30 kvm -- -device intel-iommu,intremap=on,eim=on,x-scalable-mode=on,aw-bits=48,caching-mode=on
scenario "iommu-intel-topology" "$(intel 18 "$VTD_PLAIN")" "$ISO" bios "$Q35_SPLIT" 512M 2 30 kvm -- -device intel-iommu,intremap=on,eim=off "${PCI_TOPO[@]}"
has_uefi && scenario "iommu-intel-uefi" "$(intel 6 "$VTD_PLAIN")" "$ISO" uefi "$Q35_SPLIT" 512M 2 30 kvm -- -device intel-iommu,intremap=on,eim=off
scenario "iommu-amd" "$(amd 6)" "$ISO" bios "$Q35_SPLIT" 512M 2 30 kvm -- -device amd-iommu,intremap=on
scenario "iommu-amd-topology" "$(amd 18)" "$ISO" bios "$Q35_SPLIT" 512M 2 30 kvm -- -device amd-iommu,intremap=on "${PCI_TOPO[@]}"
has_uefi && scenario "iommu-amd-uefi" "$(amd 6)" "$ISO" uefi "$Q35_SPLIT" 512M 2 30 kvm -- -device amd-iommu,intremap=on
# A device that really does DMA (QEMU's edu, driven by a kernel test): its
# write arrives with no IOMMU, and with one it reaches two pages it was
# given and is blocked from the rest, on Intel (legacy and scalable mode)
# and AMD, and behind a bridge whose ID its requests carry. A second one,
# given nothing, reaches nothing. Then a display controller,
# which may only read the framebuffer in RAM, beside a USB controller with
# nothing reserved for it.
EDU=(-device edu,dma_mask=0xffffffffffffffff,addr=8 -device edu,dma_mask=0xffffffffffffffff,addr=9)
EDU_ON="$(dma_line 'reads and writes 0x[0-9a-f]+000-0x[0-9a-f]+fff only') && $(dma_line 'reads 0x[0-9a-f]+000-0x[0-9a-f]+fff only') && ^iommu: blocking DMA with 1 of 1 units; 1 devices reach memory reserved for them; 0 warnings\$"
# QEMU 8.2's AMD unit blocks without recording it, so only Intel's is read.
EDU_BLOCKED=' && ^iommu 0: blocked [0-9a-f:.]+: .* 0x[0-9a-f]+000'
EDU_PASS=' && ^KTEST PASS .*iommu_blocks_a_real_devices_dma$ && ^KTEST PASS .*iommu_blocks_a_real_devices_forged_interrupts$ && ^KTEST PASS .*iommu_lets_a_listed_hpets_messages_through$ && ^KTEST PASS .*dma_driver_moves_data_through_its_buffers$ && ^KTEST PASS .*dma_driver_reaches_nothing_it_gave_back$ && ^KTEST PASS .*dma_driver_addresses_fit_the_device$'
VTD_SCALABLE='version [0-9.]+, 48-bit addresses, 3/4 levels, scalable mode, .*, caching mode yes'
scenario "dma-attack-no-iommu" "boot:^iommu: none .*; 0 warnings\$$EDU_PASS" "$ISO" bios q35 512M 2 30 kvm -- "${EDU[@]}"
scenario "dma-attack-intel" "$(intel 8 "$VTD_PLAIN" "$EDU_ON")$EDU_BLOCKED$EDU_PASS" "$ISO" bios "$Q35_SPLIT" 512M 2 30 kvm -- -device intel-iommu,intremap=on,eim=off "${EDU[@]}"
has_uefi && scenario "dma-attack-intel-uefi" "$(intel 8 "$VTD_PLAIN" "$EDU_ON")$EDU_BLOCKED$EDU_PASS" "$ISO" uefi "$Q35_SPLIT" 512M 2 30 kvm -- -device intel-iommu,intremap=on,eim=off "${EDU[@]}"
scenario "dma-attack-intel-scalable" "$(intel 8 "$VTD_SCALABLE" "$EDU_ON")$EDU_BLOCKED$EDU_PASS" "$ISO" bios "$Q35_SPLIT" 512M 2 30 kvm -- -device intel-iommu,intremap=on,eim=off,x-scalable-mode=on,aw-bits=48,caching-mode=on "${EDU[@]}"
scenario "dma-attack-intel-behind-bridge" "$(intel 9 "$VTD_PLAIN" "$EDU_ON")$EDU_BLOCKED$EDU_PASS" "$ISO" bios "$Q35_SPLIT" 512M 2 30 kvm -- -device intel-iommu,intremap=on,eim=off -device pcie-root-port,id=rp,chassis=9,slot=9 -device pcie-pci-bridge,id=pb,bus=rp -device edu,dma_mask=0xffffffffffffffff,bus=pb,addr=2
scenario "dma-attack-amd" "$(amd 8 "$EDU_ON")$EDU_PASS" "$ISO" bios "$Q35_SPLIT" 512M 2 30 kvm -- -device amd-iommu,intremap=on "${EDU[@]}"
has_uefi && scenario "dma-attack-amd-uefi" "$(amd 8 "$EDU_ON")$EDU_PASS" "$ISO" uefi "$Q35_SPLIT" 512M 2 30 kvm -- -device amd-iommu,intremap=on "${EDU[@]}"
# QEMU 8.2's AMD unit takes a device behind a bridge for 00:00.0, so what
# is given to one can't be shown there, only that nothing gets through.
scenario "dma-attack-amd-behind-bridge" "$(amd 10 "$EDU_ON")$EDU_PASS" "$ISO" bios "$Q35_SPLIT" 512M 2 30 kvm -- -device amd-iommu,intremap=on -device edu,dma_mask=0xffffffffffffffff,addr=8 -device pcie-root-port,id=rp,chassis=9,slot=9 -device pcie-pci-bridge,id=pb,bus=rp -device edu,dma_mask=0xffffffffffffffff,bus=pb,addr=2
# The test DMA driver: a device behind a hotplug-capable root port with no
# IOMMU, and two behind one bridge to conventional PCI, which share an ID
# and so a domain.
scenario "dma-driver-root-port" "boot:^iommu: none .*; 0 warnings\$$EDU_PASS" "$ISO" bios q35 512M 2 40 kvm -- -device pcie-root-port,id=rp,chassis=9,slot=9 -device edu,dma_mask=0xffffffffffffffff,bus=rp
# Hotplug ports with no IOMMU (kernel/src/dma/ports.rs): a device that was
# there at boot works, is pulled out and put back, and one is put in an empty
# port; both ports end up closed. QEMU hands slots to the kernel only with
# its ACPI hotplug off.
EDU_DEVICE=edu,dma_mask=0xffffffffffffffff
QEMU_SEND=('^hotplug: now pull$=>device_del e' "^hotplug: now put back\$=>device_add $EDU_DEVICE,id=e,bus=rp"
    "^hotplug: now fill\$=>device_add $EDU_DEVICE,id=f,bus=rq" '^hotplug: now empty it$=>device_del f')
scenario "dma-hotplug-swap" "boot:^iommu: none .*; 0 warnings\$ && ^dma: 2 hotplug ports without an IOMMU, 0 closed; && ^dma: port 0000:00:03\.0 closed: its slot changed since boot; && ^dma: port 0000:00:04\.0 closed: its slot changed since boot; && ^hotplug: passed\$" build/optimal-ktest-hotplug.iso bios q35 512M 2 40 kvm -- -global ICH9-LPC.acpi-pci-hotplug-with-bridge-support=off -device pcie-root-port,id=rp,chassis=9,slot=9 -device pcie-root-port,id=rq,chassis=8,slot=8 -device "$EDU_DEVICE,id=e,bus=rp"
QEMU_SEND=()
# Where the firmware's AML names an external port, every hotplug port counts
# as one: a device there at boot is refused too, and one below a port with no
# hotplug isn't.
scenario "dma-hotplug-external" "boot:^iommu: none .*; 0 warnings\$ && ^dma: port 0000:00:03\.0 closed: it may lead out of the case; no DMA && ^dma: 1 hotplug ports without an IOMMU, 1 closed;$EDU_PASS && ^KTEST PASS .*dma_closed_ports_stay_closed\$" "$ISO" bios q35 512M 2 40 kvm -- -acpitable "file=$AQ/ssdt-external.bin" -device pcie-root-port,id=rp,chassis=9,slot=9 -device pcie-root-port,id=rq,chassis=8,slot=8,hotplug=off -device "$EDU_DEVICE,bus=rp" -device "$EDU_DEVICE,bus=rq"
BRIDGED=(-device pcie-root-port,id=rp,chassis=9,slot=9 -device pcie-pci-bridge,id=pb,bus=rp -device edu,dma_mask=0xffffffffffffffff,bus=pb,addr=2 -device edu,dma_mask=0xffffffffffffffff,bus=pb,addr=3)
scenario "dma-driver-intel-one-bridge" "$(intel 10 "$VTD_PLAIN" "$EDU_ON")$EDU_BLOCKED$EDU_PASS" "$ISO" bios "$Q35_SPLIT" 512M 2 40 kvm -- -device intel-iommu,intremap=on,eim=off "${BRIDGED[@]}"
# Devices that can reach each other without passing the unit share a domain
# (optimal_pci::acs): below a switch whose root port has no ACS, and the
# functions of one device. Devices below two root ports each have their own.
# (QEMU's switch ports have no ACS; with it: the crate's tests.)
SPLIT_SWITCH=(-device x3130-upstream,id=up,bus=rp
    -device xio3130-downstream,id=dn1,bus=up,chassis=2,slot=1
    -device xio3130-downstream,id=dn2,bus=up,chassis=3,slot=2
    -device edu,dma_mask=0xffffffffffffffff,bus=dn1 -device edu,dma_mask=0xffffffffffffffff,bus=dn2)
CHIPSET='0000:00:1f\.0 0000:00:1f\.2 0000:00:1f\.3'
# acs <functions> <ports with ACS, of all> <groups> <the devices' group>
acs() { echo "$(intel "$1" "$VTD_PLAIN" "$EDU_ON")$EDU_BLOCKED$EDU_PASS && ^pci: not kept apart: $CHIPSET\$ && ^pci: access control on $2 root and switch ports; $3 groups not kept apart; 0 warnings\$${4:+ && ^pci: not kept apart: $4\$} && ^KTEST PASS .*pci_access_control_stays_on\$"; }
scenario "acs-switch-off" "$(acs 12 '0 of 3' 2 '0000:00:03\.0 0000:01:00\.0 0000:02:00\.0 0000:02:01\.0 0000:03:00\.0 0000:04:00\.0')" "$ISO" bios "$Q35_SPLIT" 512M 2 40 kvm -- -device intel-iommu,intremap=on,eim=off -device pcie-root-port,id=rp,chassis=9,slot=9,disable-acs=on "${SPLIT_SWITCH[@]}"
scenario "acs-switch" "$(acs 12 '1 of 3' 2 '0000:02:00\.0 0000:02:01\.0 0000:03:00\.0 0000:04:00\.0')" "$ISO" bios "$Q35_SPLIT" 512M 2 40 kvm -- -device intel-iommu,intremap=on,eim=off -device pcie-root-port,id=rp,chassis=9,slot=9 "${SPLIT_SWITCH[@]}"
scenario "acs-functions" "$(acs 9 '1 of 1' 2 '0000:01:00\.0 0000:01:00\.1')" "$ISO" bios "$Q35_SPLIT" 512M 2 40 kvm -- -device intel-iommu,intremap=on,eim=off -device pcie-root-port,id=rp,chassis=9,slot=9 -device edu,dma_mask=0xffffffffffffffff,bus=rp,addr=0.0,multifunction=on -device edu,dma_mask=0xffffffffffffffff,bus=rp,addr=0.1
scenario "acs-ports" "$(acs 10 '1 of 2' 1)" "$ISO" bios "$Q35_SPLIT" 512M 2 40 kvm -- -device intel-iommu,intremap=on,eim=off -device pcie-root-port,id=rp,chassis=9,slot=9 -device pcie-root-port,id=rq,chassis=8,slot=8,disable-acs=on -device edu,dma_mask=0xffffffffffffffff,bus=rp -device edu,dma_mask=0xffffffffffffffff,bus=rq
# A device that causes faults as fast as it can (kernel/src/iommu/storm.rs):
# stopped at the 101st, no longer recorded, and the unit not listened to
# while it floods, in both Intel modes and on AMD.
STORM="^iommu 0: 00:08\\.0 caused [0-9]+ faults, more than 100 in a second; blocked and not recorded since [0-9]+ ms; stopped 0000:00:08\\.0\$ && ^iommu 0: more than 1000 faults in a second; looking every millisecond\$ && ^iommu 0: under 1000 faults in a second again\$ && ^faultstorm: passed\$"
STORM_EDU=(-device "$EDU_DEVICE,addr=8")
scenario "iommu-storm-intel" "$(intel 7 "$VTD_PLAIN" "$EDU_ON") && $STORM" build/optimal-ktest-faultstorm.iso bios "$Q35_SPLIT" 512M 2 40 kvm -- -device intel-iommu,intremap=on,eim=off "${STORM_EDU[@]}"
scenario "iommu-storm-intel-scalable" "$(intel 7 "$VTD_SCALABLE" "$EDU_ON") && $STORM" build/optimal-ktest-faultstorm.iso bios "$Q35_SPLIT" 512M 2 40 kvm -- -device intel-iommu,intremap=on,eim=off,x-scalable-mode=on,aw-bits=48,caching-mode=on "${STORM_EDU[@]}"
scenario "iommu-storm-amd" "$(amd 7 "$EDU_ON") && $STORM" build/optimal-ktest-faultstorm.iso bios "$Q35_SPLIT" 512M 2 40 kvm -- -device amd-iommu,intremap=on "${STORM_EDU[@]}"
# A device that does DMA wherever it likes (scripts/hostile-device.py, on
# QEMU 10.2; kernel/src/iommu/hostile.rs): with no IOMMU, all it tries goes
# through. With one, nothing outside its buffers does, on the root bus and
# behind a root port, nor a message that is not its own, and it is stopped
# when it does not give up. QEMU 10.2's AMD unit applies its tables to
# nothing without dma-remap=on. It takes a device behind a port for 00:00.0,
# so there that device is given no buffers.
HOSTILE=build/optimal-ktest-hostile.iso
HOSTILE_UNIT="$REMAPS && ^iommu: blocking DMA with 1 of 1 units; 0 devices reach memory reserved for them; 0 warnings\$ && ^hostile: passed\$ && ^iommu 0: [0-9a-f:.]+ caused [0-9]+ faults, more than 100 in a second"
HOSTILE_AMD="$HOSTILE_UNIT && ^dma: 0000:[0-9a-f:.]+ left on: it is an IOMMU\$ && ^dma: .*; left on: 1 functions, 0 bridges above them, 0 exposed; 0 warnings\$"
PORT=(-device pcie-root-port,id=rp,chassis=9,slot=9)
VTD_VFIO=intel-iommu,intremap=on,eim=off,caching-mode=on
QEMU_HOSTILE='"addr":"8"'
scenario "hostile-no-iommu" "boot:^iommu: none .*; 0 warnings\$ && ^hostile: with no IOMMU, all of it went through\$" "$HOSTILE" bios q35 512M 2 40 kvm
scenario "hostile-intel" "boot:$HOSTILE_UNIT; .* stopped 0000:00:08\.0\$" "$HOSTILE" bios "$Q35_SPLIT" 512M 2 60 kvm -- -device "$VTD_VFIO"
scenario "hostile-intel-scalable" "boot:$HOSTILE_UNIT; .* stopped 0000:00:08\.0\$" "$HOSTILE" bios "$Q35_SPLIT" 512M 2 60 kvm -- -device "$VTD_VFIO,x-scalable-mode=on,aw-bits=48"
scenario "hostile-amd" "boot:$HOSTILE_AMD && ^iommu 0: .*; stopped 0000:00:08\.0\$" "$HOSTILE" bios "$Q35_SPLIT" 512M 2 60 kvm -- -device amd-iommu,intremap=on,dma-remap=on
QEMU_HOSTILE='"bus":"rp"'
scenario "hostile-intel-root-port" "boot:$HOSTILE_UNIT; .* stopped 0000:01:00\.0\$" "$HOSTILE" bios "$Q35_SPLIT" 512M 2 60 kvm -- -device "$VTD_VFIO" "${PORT[@]}"
scenario "hostile-amd-root-port" "boot:$HOSTILE_AMD" "$HOSTILE" bios "$Q35_SPLIT" 512M 2 60 kvm -- -device amd-iommu,intremap=on,dma-remap=on "${PORT[@]}"
# The same device already at work when the kernel gets there: the quirk
# injector starts it in the firmware, and it writes to one page about 2000
# times a second, through ExitBootServices and the kernel's start, until its
# writes stop landing. The kernel names the time it was open.
if has_uefi && [ -f "$QUIRK_EFI" ]; then
    HANDOFF="$QDIR/hostile-handoff.img"
    CMDLINE="hostile=handoff" quirk_img hostile-handoff hostile-dma
    LANDED="$(quirk_lines hostile-dma) && ^iommu: blocking DMA with 1 of 1 units; 0 devices .*; 0 warnings\$ && ^dma: .*, 0 exposed; 0 warnings\$ && ^hostile: [1-9][0-9]* writes landed before the kernel stopped it, none of [1-9][0-9]* since\$ && ^boot DMA window: open until [0-9]+ ms after the kernel's entry; the firmware left 1 of 1 units off\$"
    QEMU_HOSTILE='"addr":"8"'
    scenario "hostile-handoff-intel" "boot:$LANDED" "$HANDOFF" uefi "$Q35_SPLIT" 512M 2 60 kvm -- -device "$VTD_VFIO"
    scenario "hostile-handoff-intel-scalable" "boot:$LANDED" "$HANDOFF" uefi "$Q35_SPLIT" 512M 2 60 kvm -- -device "$VTD_VFIO,x-scalable-mode=on,aw-bits=48"
    scenario "hostile-handoff-amd" "boot:$LANDED" "$HANDOFF" uefi "$Q35_SPLIT" 512M 2 60 kvm -- -device amd-iommu,intremap=on,dma-remap=on
    scenario "hostile-handoff-no-iommu" "boot:$(quirk_lines hostile-dma) && ^hostile: with no IOMMU, its bus mastering is all that stops it\$ && ^boot DMA window: open; with no IOMMU" "$HANDOFF" uefi q35 512M 2 60 kvm
    QEMU_HOSTILE='"bus":"rp"'
    scenario "hostile-handoff-root-port" "boot:$LANDED" "$HANDOFF" uefi "$Q35_SPLIT" 512M 2 60 kvm -- -device "$VTD_VFIO" "${PORT[@]}"
fi
QEMU_HOSTILE=""
# Units that firmware left on (iommudirt=, kernel/src/iommu/dirt.rs): the
# device writes RAM through the firmware's tables, and after the kernel took
# the unit over, which stays on throughout, it can't write the same page
# again. In both Intel modes, the plain one also where the kernel would
# pick the other; on AMD with a whole device table to rewrite, with one for
# bus 0 only, with one in memory the kernel had already taken as free, and
# with a feature on that the kernel does not know. One Intel unit has
# interrupt remapping on too, with a table that blocks everything.
left_on() { echo "boot:^iommudirt: applied: $1; edu wrote .* && $REMAPS && ^iommu 0: at 0x[0-9a-f]+, segment 0, 8 functions; .*firmware left ($2) && ^iommu: blocking DMA with 1 of 1 units; 1 devices reach memory reserved for them; ${3:-0} warnings\$$EDU_PASS"; }
AMD_SELF=' && ^dma: .*; left on: 1 functions, 0 bridges above them, 0 exposed; 0 warnings$'
LEFT=build/optimal-ktest-iommudirt
scenario "iommu-left-on-legacy" "$(left_on legacy 'translation on')$EDU_BLOCKED" "$LEFT-legacy.iso" bios "$Q35_SPLIT" 512M 2 30 kvm -- -device intel-iommu,intremap=on,eim=off "${EDU[@]}"
scenario "iommu-left-on-legacy-of-both" "$(left_on legacy 'translation on')$EDU_BLOCKED" "$LEFT-legacy.iso" bios "$Q35_SPLIT" 512M 2 30 kvm -- -device intel-iommu,intremap=on,eim=off,x-scalable-mode=on,aw-bits=48,caching-mode=on "${EDU[@]}"
scenario "iommu-left-on-scalable" "$(left_on scalable 'translation on')$EDU_BLOCKED" "$LEFT-scalable.iso" bios "$Q35_SPLIT" 512M 2 30 kvm -- -device intel-iommu,intremap=on,eim=off,x-scalable-mode=on,aw-bits=48,caching-mode=on "${EDU[@]}"
scenario "iommu-left-on-remap" "$(left_on remap 'translation on, interrupt remapping on')$EDU_BLOCKED" "$LEFT-remap.iso" bios "$Q35_SPLIT" 512M 2 30 kvm -- -device intel-iommu,intremap=on,eim=off "${EDU[@]}"
scenario "iommu-left-on-amd" "$(left_on table 'it on')$AMD_SELF" "$LEFT-table.iso" bios "$Q35_SPLIT" 512M 2 30 kvm -- -device amd-iommu,intremap=on "${EDU[@]}"
scenario "iommu-left-on-amd-small" "$(left_on small 'it on')$AMD_SELF" "$LEFT-small.iso" bios "$Q35_SPLIT" 512M 2 30 kvm -- -device amd-iommu,intremap=on "${EDU[@]}"
scenario "iommu-left-on-amd-lost" "$(left_on lost 'it on' 1)$AMD_SELF && ^iommu: warning: firmware left the unit at 0xfed80000 on, and its device table can't be kept" "$LEFT-lost.iso" bios "$Q35_SPLIT" 512M 2 30 kvm -- -device amd-iommu,intremap=on "${EDU[@]}"
scenario "iommu-left-on-amd-parts" "$(left_on parts 'it on' 1)$AMD_SELF && ^iommu: warning: firmware left the unit at 0xfed80000 on, and its device table can't be kept \(the unit uses features the kernel does not know" "$LEFT-parts.iso" bios "$Q35_SPLIT" 512M 2 30 kvm -- -device amd-iommu,intremap=on "${EDU[@]}"
# Timer events from the HPET through the unit: the firmware's table names no
# ID for the HPET, so its messages (hpet.msi=on) are not used, and it raises
# them on an I/O APIC pin, whose entry the kernel has to change for that. And
# units that can't remap interrupts, which the boot log has to say.
NO_FSB="^iommu: warning: interrupt not remapped: the firmware's table names no unit for HPET 0$"
HPET_PIN='^timer: .*hpet comparator [0-9]+ on GSI [0-9]+ .*events hpet one-shot;'
scenario "iommu-intel-hpet" "$(intel 6 "$VTD_PLAIN") && $HPET_PIN && $NO_FSB" build/optimal-ktest-notimer-lapic.iso bios "$Q35_SPLIT" 512M 2 30 kvm -- -global hpet.msi=on -device intel-iommu,intremap=on,eim=off
scenario "iommu-amd-hpet" "$(amd 6) && $HPET_PIN && $NO_FSB" build/optimal-ktest-notimer-lapic.iso bios "$Q35_SPLIT" 512M 2 30 kvm -- -global hpet.msi=on -device amd-iommu,intremap=on
scenario "iommu-intel-no-remapping" "boot:$UNITS_ON && ^iommu: interrupts not remapped \(no unit can\), so any device can raise any interrupt\$" "$ISO" bios "$Q35_SPLIT" 512M 2 30 kvm -- -device intel-iommu,intremap=off
has_uefi && scenario "iommu-intel-display-uefi" "boot:$(dma_line 'reads 0x[0-9a-f]+-0x[0-9a-f]+ only') && ^iommu: blocking DMA with 1 of 1 units; 1 devices reach memory reserved for them; 0 warnings\$ && ^dma: .*; left on: 2 functions, 0 bridges above them, 0 exposed; framebuffer in RAM; 0 warnings\$" "$ISO" uefi "$Q35_SPLIT" 512M 2 30 kvm -- -device intel-iommu,intremap=on,eim=off -vga none -device ramfb -device virtio-gpu-pci,addr=4 -device usb-ehci,id=ehci,addr=5 -device usb-kbd,bus=ehci.0

# Bus mastering off at boot (step 1c4b2). USB controllers firmware left
# running stay on: an EHCI and a UHCI one on the root bus and an xHCI one
# behind a root port and a conventional bridge, which stay on with it and
# leave the network card beside it exposed. SeaBIOS leaves only what it
# used on; OVMF leaves everything on, the bridges too. Then an emulated
# framebuffer in RAM (ramfb): with it a display controller stays on, and
# without one nothing does. The kernel tests read every command register
# back.
USB_KEPT=(-device usb-ehci,id=ehci,addr=3 -device usb-kbd,bus=ehci.0 -device piix3-usb-uhci,addr=4
    -device pcie-root-port,id=rp,chassis=9,slot=9,addr=5 -device pcie-pci-bridge,id=pb,bus=rp
    -device qemu-xhci,id=xhci,bus=pb,addr=1 -device usb-kbd,bus=xhci.0 -device e1000,bus=pb,addr=2)
USB_LINE='left on: a USB controller firmware left running$'
USB_KEPT_EXPECT="boot:^dma: 0000:00:03.0 $USB_LINE && ^dma: 0000:00:04.0 $USB_LINE && ^dma: 0000:02:01.0 $USB_LINE && ^dma: bridges above those left on: 0000:00:05.0 0000:01:00.0\$ && ^dma: exposed below them .*: 0000:02:02.0\$ && ^dma: bus mastering off on 0 bridges, then 7 functions \([0-9]+ were on\); left on: 3 functions, 2 bridges above them, 1 exposed; 0 warnings\$"
scenario "dma-usb-kept" "$USB_KEPT_EXPECT" "$ISO" bios q35 512M 2 30 kvm -- "${USB_KEPT[@]}"
has_uefi && scenario "dma-usb-kept-uefi" "$USB_KEPT_EXPECT" "$ISO" uefi q35 512M 2 30 kvm -- "${USB_KEPT[@]}"
# Through the legacy ports (the pc machine has no MCFG).
scenario "dma-usb-kept-pc" "boot:^acpi: .*; 0 warnings\$ && ^dma: 0000:00:05.0 $USB_LINE && ^dma: .*; left on: 1 functions, 0 bridges above them, 0 exposed; 0 warnings\$" "$ISO" bios pc 512M 2 30 kvm -- -device usb-ehci,id=ehci,addr=5 -device usb-kbd,bus=ehci.0
# OVMF leaves the 7 bridges of the PCI topology above on.
has_uefi && scenario "dma-bridges-off-uefi" "boot:^dma: bus mastering off on 7 bridges, then 11 functions \(18 were on\); left on: 0 functions, 0 bridges above them, 0 exposed; 0 warnings\$" "$ISO" uefi q35 512M 2 30 kvm -- "${PCI_TOPO[@]}"
has_uefi && scenario "dma-framebuffer-in-ram-uefi" "boot:^dma: .*; left on: 0 functions, 0 bridges above them, 0 exposed; framebuffer in RAM; 0 warnings\$" "$ISO" uefi q35 512M 2 30 kvm -- -vga none -device ramfb
has_uefi && scenario "dma-display-kept-uefi" "boot:^dma: 0000:00:04.0 left on: a display controller, and it reads the screen from RAM\$ && ^dma: .*; left on: 1 functions, 0 bridges above them, 0 exposed; framebuffer in RAM; 0 warnings\$" "$ISO" uefi q35 512M 2 30 kvm -- -vga none -device ramfb -device virtio-gpu-pci,addr=4

# MCFG quirks from the firmware-quirk injector (step 1c4a2), on the same
# topology. With the MCFG taken out of both root tables, q35 must fall back
# to the legacy ports and still find all 18 functions (the scan reads only
# the first 256 bytes). With segment 0's range split in two out of order
# (buses 128-255, then 0-127) plus a segment 1 entry aliasing segment 0's
# ECAM, the split must be used as one range and the alias refused, or
# every function would be found twice; bus 129 is reached through the
# second entry. The ktests check that segment 1 reads as nothing.
if has_uefi && [ -f "$QUIRK_EFI" ]; then
    quirk_img pci-mcfg-missing acpi-mcfg-missing
    scenario "pci-mcfg-missing" "boot:$(quirk_lines acpi-mcfg-missing) && ^acpi: XSDT rev 2, [0-9]+ tables \[FACP APIC HPET WAET( BGRT)? DSDT\]; .*; 0 warnings\$ && ^pci: legacy ports \(no usable MCFG\), segment 0 buses 0-255; 18 functions, 7 bridges; 0 warnings\$ && ^pci 0000:81:00.0 1af4:1041 " "$QDIR/pci-mcfg-missing.img" uefi q35 512M 2 30 kvm -- "${PCI_TOPO[@]}"
    quirk_img pci-mcfg-split acpi-mcfg-split
    scenario "pci-mcfg-split" "boot:$(quirk_lines acpi-mcfg-split) && ^OPTIMAL-QUIRK: detail: MCFG at 0x[0-9a-f]+ replaced by 0x[0-9a-f]+: segment 0 buses 128-255 and 0-127, segment 1 buses 0-255, all at 0x[0-9a-f]+\$ && ^acpi: XSDT rev 2, [0-9]+ tables \[FACP APIC HPET MCFG WAET( BGRT)? DSDT\]; .*; 1 warnings\$ && ^acpi: warning: MCFG: 1 entries unusable \(zero or misaligned base, bad bus range, or overlapping\)\$ && ^pci: ecam, segment 0 buses 128-255 at 0x[0-9a-f]+ \+ 0-127 at 0x[0-9a-f]+; 18 functions, 7 bridges; 0 warnings\$ && ^pci 0000:81:00.0 1af4:1041 " "$QDIR/pci-mcfg-split.img" uefi q35 512M 2 30 kvm -- "${PCI_TOPO[@]}"
fi

# ---------------------------------------------------------------------------
# CPU microcode (kernel/src/microcode.rs), with made-up updates from
# scripts/microcode-test-blob.py. With the hypervisor bit hidden the kernel
# treats the virtual CPU as a real one: it picks the update for it and
# writes the load MSR, which QEMU and KVM ignore, so it must notice that the
# revision did not change and carry on. (The success path runs on a model
# CPU in the kernel's own tests.)
UC_ISO=build/optimal-ktest-microcode.iso
UC_INTEL=Haswell,family=6,model=60,stepping=3,-hypervisor
UC_AMD=EPYC-Rome,-hypervisor
uc_not_taken() { echo "^microcode: warning: update $1 was not loaded: the CPU did not take it\$"; }
scenario "microcode-guest" "boot:^microcode: the host's \(running under a hypervisor\); 0 warnings\$" "$UC_ISO" bios q35 512M 2 40 tcg -- -cpu max
scenario "microcode-intel-not-taken" "boot:^microcode: Intel 000306c3 platform 0x01, revision 0x21 \(update failed\); 1 warnings\$ && $(uc_not_taken 0x28)" "$UC_ISO" bios q35 512M 2 40 tcg -- -cpu "$UC_INTEL,ucode-rev=0x2100000000"
scenario "microcode-intel-current" "boot:^microcode: Intel 000306c3 platform 0x01, revision 0x28 \(nothing newer\); 0 warnings\$" "$UC_ISO" bios q35 512M 2 40 tcg -- -cpu "$UC_INTEL,ucode-rev=0x2800000000"
scenario "microcode-intel-no-update" "boot:^microcode: Intel 000306c4 platform 0x01, revision 0x1 \(no update for this CPU\); 0 warnings\$" "$UC_ISO" bios q35 512M 2 40 tcg -- -cpu "Haswell,family=6,model=60,stepping=4,-hypervisor,ucode-rev=0x100000000"
scenario "microcode-no-module" "boot:^microcode: Intel 000306c3 platform 0x01, revision 0x21 \(no module\); 0 warnings\$" "$ISO" bios q35 512M 2 40 tcg -- -cpu "$UC_INTEL,ucode-rev=0x2100000000"
# AMD: the newest patch needs a later base than this CPU runs, so the one
# before it is tried, from an aligned copy (a container leaves it at an odd
# offset).
UC_HELD='^microcode: warning: update 0x8301090 needs microcode 0x8301080 or later from the firmware first; '
scenario "microcode-amd-not-taken" "boot:^microcode: AMD 00830f10, revision 0x8301034 \(update failed\); 2 warnings\$ && $UC_HELD && $(uc_not_taken 0x830107c)" "$UC_ISO" bios q35 512M 2 40 tcg -- -cpu "$UC_AMD,ucode-rev=0x8301034"
scenario "microcode-amd-held-back" "boot:^microcode: AMD 00830f10, revision 0x830107c \(newer update held back\); 1 warnings\$ && $UC_HELD" "$UC_ISO" bios q35 512M 2 40 tcg -- -cpu "$UC_AMD,ucode-rev=0x830107c"
has_uefi && scenario "microcode-amd-uefi" "boot:^microcode: AMD 00830f10, revision 0x8301090 \(nothing newer\); 0 warnings\$" "$UC_ISO" uefi q35 512M 2 40 tcg -- -cpu "$UC_AMD,ucode-rev=0x8301090"
# A blob cut short inside AMD's part: the Intel updates before it still count.
scenario "microcode-cut-short" "boot:^microcode: Intel 000306c3 platform 0x01, revision 0x28 \(nothing newer\); 1 warnings\$ && ^microcode: warning: the module makes no sense from offset 0x[0-9a-f]+ on; only the 4 updates before it are used\$" build/optimal-ktest-microcode-cut.iso bios q35 512M 2 40 tcg -- -cpu "$UC_INTEL,ucode-rev=0x2800000000"
scenario "microcode-two-modules" "boot:^microcode: Intel 000306c3 platform 0x01, revision 0x21 \(no module\); 1 warnings\$ && ^microcode: warning: more than one microcode module; no microcode loaded\$" build/optimal-ktest-microcode-twice.iso bios q35 512M 2 40 tcg -- -cpu "$UC_INTEL,ucode-rev=0x2100000000"
# The vendors' real files, as shipped: Intel's last update for a Nehalem
# desktop, and AMD's for an EPYC Rome, are found among all of them and tried.
# (Not a Haswell: its real update is for platform bits 1, 4 and 5, and QEMU
# is always bit 0.)
UC_REAL=build/optimal-ktest-microcode-vendor.iso
UC_NEHALEM="Nehalem,vendor=GenuineIntel,family=6,model=30,stepping=5,-hypervisor"
scenario "microcode-vendor-intel" "boot:^microcode: Intel 000106e5 platform 0x01, revision 0x7 \(update failed\); 1 warnings\$ && $(uc_not_taken 0xa)" "$UC_REAL" bios q35 512M 2 40 tcg -- -cpu "$UC_NEHALEM,ucode-rev=0x700000000"
scenario "microcode-vendor-amd" "boot:^microcode: AMD 00830f10, revision 0x8301034 \(update failed\); 1 warnings\$ && $(uc_not_taken 0x830107c)" "$UC_REAL" bios q35 128M 1 40 tcg -- -cpu "$UC_AMD,ucode-rev=0x8301034"
has_uefi && scenario "microcode-vendor-current-uefi" "boot:^microcode: Intel 000106e5 platform 0x01, revision 0xa \(nothing newer\); 0 warnings\$" "$UC_REAL" uefi q35 128M 2 40 tcg -- -cpu "$UC_NEHALEM,ucode-rev=0xa00000000"
# The same under KVM, whose MSR handling is its own.
if [ "$KVM" = yes ]; then
    scenario "microcode-intel-not-taken-kvm" "boot:^microcode: Intel 000306c3 platform 0x01, revision 0x21 \(update failed\); 1 warnings\$ && $(uc_not_taken 0x28)" "$UC_ISO" bios q35 512M 2 30 kvm -- -cpu "host,-invtsc,-tsc-deadline,vendor=GenuineIntel,family=6,model=60,stepping=3,-hypervisor,ucode-rev=0x2100000000"
    scenario "microcode-amd-not-taken-kvm" "boot:^microcode: AMD 00830f10, revision 0x8301034 \(update failed\); 2 warnings\$ && $UC_HELD && $(uc_not_taken 0x830107c)" "$UC_ISO" bios q35 512M 2 30 kvm -- -cpu "host,-invtsc,-tsc-deadline,vendor=AuthenticAMD,family=23,model=49,stepping=0,-hypervisor,ucode-rev=0x8301034"
fi

# ---------------------------------------------------------------------------
# Every vCPU of a 16-core VM squeezed onto one host core: vCPUs get preempted
# at random points, like a laptop under heavy load or an oversold cloud VM.
QEMU_WRAP=(taskset -c 0)
scenario "contention-16-vcpus-on-1-core" boot "$ISO" bios q35 1G 16 60 kvm
QEMU_WRAP=(taskset -c 0)
has_uefi && scenario "contention-16-vcpus-on-1-core-uefi" boot "$ISO" uefi q35 1G 16 60 kvm
QEMU_WRAP=()

if command -v stress-ng >/dev/null; then
    # Load every host core (CPU, cache and memory pressure) and boot through it.
    stress-ng --cpu 0 --cache 2 --vm 2 --vm-bytes 25% --timeout 0 --quiet &
    stress=$!
    scenario "loaded-host-smp4" boot "$ISO" bios q35 1G 4 60 kvm
    has_uefi && scenario "loaded-host-smp4-uefi" boot "$ISO" uefi q35 1G 4 60 kvm
    scenario "loaded-host-tcg-smp8" boot "$ISO" bios q35 1G 8 60 tcg
    QEMU_WRAP=(taskset -c 0)
    scenario "loaded-host-and-squeezed" boot "$ISO" bios q35 1G 8 60 kvm
    QEMU_WRAP=()
    kill "$stress" 2>/dev/null
    wait "$stress" 2>/dev/null
else
    echo "SKIP: loaded-host scenarios (stress-ng not installed)"
    skipped=$((skipped + 1))
fi

echo "===== tough conditions: $pass passed, $fail failed, $skipped skipped, ${#platform[@]} platform retries ====="
for p in "${platform[@]}"; do echo "  platform retry: $p"; done
for f in "${failed[@]}"; do echo "  failed: $f"; done
[ "$fail" -eq 0 ]
