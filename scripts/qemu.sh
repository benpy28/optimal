# Shared QEMU helpers, sourced by the test scripts.

OVMF=""
for f in /usr/share/OVMF/OVMF_CODE_4M.fd /usr/share/OVMF/OVMF_CODE.fd /usr/share/ovmf/OVMF.fd; do
    if [ -f "$f" ]; then OVMF="$f"; break; fi
done

ACCEL=()
if [ -w /dev/kvm ]; then ACCEL=(-accel kvm -cpu host); fi

# Lines that mean the kernel has finished (it halts afterwards).
# The firmware/bootloader refusal lines end Secure Boot tests early.
DONE_PATTERN='OPTIMAL: kernel booted|OPTIMAL: system halted|KERNEL PANIC|OPTIMAL: ktest .* passed|KTEST FAIL|Access Denied|PANIC|hash .* does not match|CHECKSUM MISMATCH'

# Serial log as plain text: terminal escape codes and carriage returns removed.
clean_log() {
    sed 's/\x1b\[[0-9;=?]*[A-Za-z]//g' "$1" 2>/dev/null | tr -d '\r'
}

# hang_report <monitor socket> <log>: ask QEMU where the CPU is, and save a
# screenshot as <log>.ppm (uploaded with the failure logs).
hang_report() {
    python3 - "$1" "$2" <<'PY'
import re, socket, sys, time
sock, log = sys.argv[1], sys.argv[2]
s = socket.socket(socket.AF_UNIX)
s.connect(sock)
s.settimeout(2)
def cmd(c):
    s.sendall(c.encode() + b"\n")
    time.sleep(1)
    out = b""
    try:
        while True:
            chunk = s.recv(65536)
            if not chunk:
                break
            out += chunk
    except socket.timeout:
        pass
    return out.decode(errors="replace")
cmd("")
for c in ("info status", "info registers", "screendump " + log + ".ppm"):
    out = cmd(c).replace("\r", "")
    # Keep what QEMU printed, minus its line-editing noise.
    lines = [l for l in out.split("\n") if l.strip() and "\x1b" not in l and not l.startswith("(qemu)")]
    print("$ " + c)
    print("\n".join(lines[:40]))
# The screen in VGA text mode, which is all Limine has on BIOS before its
# limine.conf is read ("serial: yes" is in there).
out = cmd("xp /2000hx 0xb8000")
cells = re.findall(r"0x([0-9a-f]{4})\b", out)
text = "".join(chr(int(c, 16) & 0xFF) if 0x20 <= int(c, 16) & 0xFF < 0x7F else " " for c in cells)
print("text screen:")
for row in range(0, len(text), 80):
    if text[row:row + 80].strip():
        print("  " + text[row:row + 80].rstrip())
PY
}

# monitor_send <monitor socket> <command>: what QEMU answers is not read; the
# log shows whether it worked.
monitor_send() {
    python3 - "$1" "$2" <<'PY'
import socket, sys, time
s = socket.socket(socket.AF_UNIX)
s.connect(sys.argv[1])
s.settimeout(5)
s.recv(4096)  # The prompt: QEMU listens now.
s.sendall(sys.argv[2].encode() + b"\n")
time.sleep(0.3)
PY
}

# Optional knobs, set by the caller before run_qemu (all default to empty):
#   QEMU_EXTRA=(...)   extra QEMU arguments (CPU model, NUMA layout, ...)
#   QEMU_ACCEL=(...)   replaces the accelerator, e.g. (-accel tcg) for a slow CPU
#   QEMU_WRAP=(...)    command prefix, e.g. (taskset -c 0) to squeeze every vCPU
#                      onto one host core
#   QEMU_MAX_RSS_MB=N  fail the run (a "HOST MEMORY:" line in the log) if
#                      QEMU's peak resident memory on the host went over N MiB
#                      (for big guests backed lazily: the guest must not make
#                      the host back memory it never needed)
#   QEMU_SEND=("<pattern>=><command>" ...)  QEMU monitor commands, in order,
#                      each sent once the log has a line matching its pattern
#   QEMU_HOSTILE=<options>  run on QEMU 10.2 (scripts/fetch-qemu.sh) with
#                      scripts/hostile-device.py attached, where these JSON
#                      members say, e.g. '"addr":"8"'
QEMU_EXTRA=()
QEMU_SEND=()
QEMU_HOSTILE=""
QEMU_WRAP=()
QEMU_ACCEL=("${ACCEL[@]}")
OVMF_SECBOOT=/usr/share/OVMF/OVMF_CODE_4M.secboot.fd

# run_qemu <iso or .img> <log> <firmware> <machine> <mem> <smp> <timeout seconds>
# Firmware is one of:
#   bios              SeaBIOS, QEMU's default
#   uefi              OVMF from the distro
#   uefi-sb           OVMF with Secure Boot on and our test keys (build/sb/VARS.fd)
#   uefi-sb-dbx       the same with sb-old.iso's Limine revoked (VARS-dbx.fd)
#   ovmf=<code.fd>    a specific OVMF build (older and newer firmware), with
#                     the OVMF_VARS.fd beside it if there is one
# Boots the ISO with serial output in <log>, and stops QEMU as soon as the
# kernel reports it is done, or when the timeout runs out.
run_qemu() {
    local iso="$1" log="$2" fw="$3" machine="$4" mem="$5" smp="$6" timeout="$7"
    local fw_args=()
    case "$fw" in
        bios) ;;
        uefi) fw_args=(-drive "if=pflash,format=raw,readonly=on,file=$OVMF") ;;
        ovmf=*)
            # A specific OVMF build, with a fresh copy of its own variable
            # store (OVMF_VARS.fd next to the code) when it has one.
            local code="${fw#ovmf=}"
            fw_args=(-drive "if=pflash,format=raw,unit=0,readonly=on,file=$code")
            if [ -f "$(dirname "$code")/OVMF_VARS.fd" ]; then
                cp "$(dirname "$code")/OVMF_VARS.fd" "$log.vars"
                fw_args+=(-drive "if=pflash,format=raw,unit=1,file=$log.vars")
            fi
            ;;
        uefi-sb | uefi-sb-dbx)
            # Secure Boot needs SMM so the OS can't rewrite the key store.
            machine="$machine,smm=on"
            cp "build/sb/VARS${fw#uefi-sb}.fd" "$log.vars"
            fw_args=(-global driver=cfi.pflash01,property=secure,value=on
                -drive "if=pflash,format=raw,unit=0,readonly=on,file=$OVMF_SECBOOT"
                -drive "if=pflash,format=raw,unit=1,file=$log.vars")
            ;;
        *) echo "run_qemu: unknown firmware $fw" >&2; return 1 ;;
    esac
    rm -f "$log"
    # A .img is a disk (scripts/quirk-image.sh), booted from a throwaway
    # overlay so a run can never change it; anything else is a CD.
    local media=(-cdrom "$iso")
    [[ "$iso" == *.img ]] && media=(-drive "format=raw,file=$iso,snapshot=on")
    local program=qemu-system-x86_64 hostile="" device=()
    if [ -n "$QEMU_HOSTILE" ]; then
        program=build/qemu-10.2/qemu
        python3 scripts/hostile-device.py "$log.dev" >"$log.device" 2>&1 &
        hostile=$!
        for _ in $(seq 100); do
            grep -q listening "$log.device" && break
            sleep 0.1
        done
        device=(-device "{\"driver\":\"vfio-user-pci\",\"socket\":{\"path\":\"$log.dev\",\"type\":\"unix\"},$QEMU_HOSTILE}")
    fi
    "${QEMU_WRAP[@]}" "$program" "${QEMU_ACCEL[@]}" -M "$machine" -m "$mem" -smp "$smp" \
        "${media[@]}" -display none -serial "file:$log" -no-reboot "${fw_args[@]}" \
        -monitor "unix:$log.mon,server,nowait" -d guest_errors,cpu_reset \
        "${QEMU_EXTRA[@]}" "${device[@]}" >"$log.qemu" 2>&1 &
    local qemu=$!
    local waited=0 done=no sent=0 send
    while kill -0 "$qemu" 2>/dev/null && [ "$waited" -lt $((timeout * 10)) ]; do
        if clean_log "$log" | grep -qaE "$DONE_PATTERN"; then
            sleep 0.5 # let the rest of the report land
            done=yes
            break
        fi
        if [ "$sent" -lt "${#QEMU_SEND[@]}" ]; then
            send="${QEMU_SEND[$sent]}"
            if clean_log "$log" | grep -qaE -- "${send%%=>*}"; then
                monitor_send "$log.mon" "${send#*=>}"
                sent=$((sent + 1))
            fi
        fi
        sleep 0.1
        waited=$((waited + 1))
    done
    if [ "$done" = no ] && kill -0 "$qemu" 2>/dev/null; then
        # Hung or silent: record where the CPU is and what the screen shows,
        # so a failure comes with evidence (firmware, bootloader or kernel?).
        hang_report "$log.mon" "$log" >"$log.hang" 2>&1
    fi
    # QEMU_WRAP programs exec QEMU, so $qemu is QEMU itself.
    local peak_kb=""
    if [ -n "${QEMU_MAX_RSS_MB:-}" ]; then
        peak_kb=$(awk '/^VmHWM:/ {print $2}' "/proc/$qemu/status" 2>/dev/null || true)
    fi
    kill "$qemu" 2>/dev/null
    wait "$qemu" 2>/dev/null
    if [ -n "$hostile" ]; then
        kill "$hostile" 2>/dev/null
        wait "$hostile" 2>/dev/null
    fi
    # Firmware and Limine draw text with terminal escape codes, one character
    # at a time; store plain text so every check can grep it.
    clean_log "$log" >"$log.txt" && mv "$log.txt" "$log"
    # Keep QEMU's own complaints (bad option, unsupported feature) with the log.
    if [ -s "$log.qemu" ]; then
        { echo "--- qemu stderr ---"; cat "$log.qemu"; } >>"$log"
    fi
    if [ -n "$hostile" ]; then
        { echo "--- hostile device ---"; cat "$log.device"; } >>"$log"
        rm -f "$log.device" "$log.dev"
    fi
    if [ -n "${QEMU_MAX_RSS_MB:-}" ]; then
        if [ -z "$peak_kb" ]; then
            echo "HOST MEMORY: QEMU's peak memory could not be read (QEMU had already exited)" >>"$log"
        elif [ $((peak_kb / 1024)) -gt "$QEMU_MAX_RSS_MB" ]; then
            echo "HOST MEMORY: QEMU peaked at $((peak_kb / 1024)) MiB, over the limit of $QEMU_MAX_RSS_MB MiB" >>"$log"
        else
            echo "host memory: QEMU peaked at $((peak_kb / 1024)) MiB (limit $QEMU_MAX_RSS_MB MiB)" >>"$log"
        fi
    fi
    if [ -s "$log.hang" ]; then
        { echo "--- hang report (no finish line within ${timeout}s) ---"; cat "$log.hang"; } >>"$log"
    fi
    rm -f "$log.qemu" "$log.vars" "$log.mon" "$log.hang"
    return 0
}
