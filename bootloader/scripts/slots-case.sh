#!/usr/bin/env bash
# slots-case.sh [case...]
# A/B slots and the loader state (DESIGN.md item 3). The ESP holds slot-a,
# slot-b and two recovery copies, each a signed config with the conformance
# kernel. OVMF runs with a writable variable store, so the state persists
# across boots; scripts/bootstate.py (an independent encoder of the record)
# sets the starting state and reads the result.
#
#   no-state       no variables: slot A on trial, one try used, written to
#                  variable 1 at version 1
#   good           slot A good: boots A, writes nothing
#   trial-fallback slot B on trial (an update), A good, and B never marked
#                  good: B boots 3 times, the 4th boot is back on A
#   bad-flag       slot B active and good but marked bad: boots A
#   both-failed    both slots bad: boots the newer recovery copy
#                  (recovery-2, SVN 3 against 2)
#   recovery-torn  both slots bad and the newer copy's config no longer
#                  matches its signature (a torn rewrite): recovery-1
#   torn-second    variable 1 valid, variable 2 garbage: uses 1, writes 2
#   newer-second   variable 2 has the newer version: it wins, the write
#                  goes to variable 1
#   write-fails    slot B on trial, A good, and every state write refused
#                  (the firmware-quirk injector's setvar-fail, as on a full
#                  variable store): boots A, the last good slot, never B,
#                  and the state is left as it was
#   write-fails-new no state and every write refused: no slot was ever
#                  marked good, so the newer recovery copy
#
# With no TPM counter or floor variable, the newest config that can boot
# sets the floor, so it also has to be what boots. In these, A is active,
# good and at SVN 3, unless said:
#   newer-slot     B at SVN 4 and on trial: B boots and uses one try
#   newer-spent    B at SVN 4 but out of tries (an update that hangs): it
#                  does not count, and A boots
#   newer-torn     B at SVN 4 but its kernel does not match its hash: A
#   newer-recovery recovery-2 at SVN 5: recovery-2 boots
#   newer-both     A on trial, B at SVN 4 on trial: B boots, one try used
#                  from B and none from A
#   newer-refused  B at SVN 4 and on trial, and state writes refused: B
#                  cannot boot, so it does not count, and A boots
#   newer-variable B at SVN 4, with a floor variable at 3: the variable is
#                  the floor and A boots
#
# An image that cannot boot gives way to the next one that can. A is active
# and good, B good, unless said:
#   bad-config     A's config does not match its signature: B boots, and the
#                  state is left as it was
#   bad-kernel     A's kernel does not match its hash, B on trial: B boots
#                  and uses one try
#   bad-trial      A on trial with a damaged kernel: its try stays used
#   bad-slots      both kernels damaged: recovery-2
#   bad-recovery   both slots marked bad, recovery-2's kernel damaged:
#                  recovery-1
#   below-floor    floor variable at 3 and A at SVN 2: B boots, before the
#                  recovery copy at SVN 5
#   bad-all        every kernel damaged: the loader stops, naming A's
#   bad-measured   bad-config with a TPM: PCR 8 and 9 hold B alone, equal to
#                  a replay on the host
#
# With a safe-mode entry in A's config (no menu asked for):
#   safe-offered   A on trial with a try already used: the menu offers safe
#                  mode for 5 s, then the normal entry boots and uses a try
#   safe-chosen    the same, and the person picks safe mode with the arrow
#                  and Enter keys: the try is given back
#   safe-not-due   A good: no menu
#
# Loader updates: loader-a is first in BootOrder and loader-b, the update,
# is tried through BootNext. The slot is good and must stay as it was.
#   loader-trial   the new loader works: it runs once, then loader-a again,
#                  because BootOrder has not changed
#   loader-hang    the new loader hangs after ExitBootServices: the next
#                  boot is back on loader-a
#   loader-torn    loader-b is cut short: loader-a runs in the same boot
#   loader-lost    neither loader directory is there: the fallback runs
#
# Raising the floor without a TPM ("commit SVN n" in the state). The request
# is for 3, the floor variable at 2, A active and good, and every image at
# SVN 3 unless said:
#   raise          the variable goes to 3 and the request is cleared; the
#                  next boot has the floor at 3 and writes nothing
#   raise-first    no floor variable yet: it is created
#   raise-trial    B on trial: the try and the raise are both written
#   raise-old      recovery-1 still at SVN 2: dropped, the floor stays
#   raise-torn     recovery-2's config does not match its signature: dropped
#   raise-done     the variable is already at 3 (the power went before the
#                  request was cleared): only the request is cleared
#   raise-planted  the variable has RUNTIME_ACCESS (made by the OS): replaced
#   raise-refused  SetVariable refused: nothing changes, the request stays
#   raise-resume   resuming a hibernation image: the request stays
#   raise-safe     safe mode picked in the menu: the request stays
#   raise-tpm      a TPM is there, so the raise is the kernel's: it stays
#
# Then the mutants: one-line breaks the cases must catch.
set -uo pipefail
cd "$(dirname "$0")/.."
OUT=$(mkdir -p ../build/ob && cd ../build/ob && pwd)
CODE=${OVMF_CODE:-/usr/share/OVMF/OVMF_CODE_4M.fd}
VARS_TEMPLATE=${OVMF_VARS_TEMPLATE:-/usr/share/OVMF/OVMF_VARS_4M.fd}
ALL="no-state good trial-fallback bad-flag both-failed recovery-torn torn-second newer-second write-fails write-fails-new newer-slot newer-spent newer-torn newer-recovery newer-both newer-refused newer-variable bad-config bad-kernel bad-trial bad-slots bad-recovery below-floor bad-all bad-measured safe-offered safe-chosen safe-not-due loader-trial loader-hang loader-torn loader-lost raise raise-first raise-trial raise-old raise-torn raise-done raise-planted raise-refused raise-resume raise-safe raise-tpm"
cases="${*:-$ALL mutants}"
SIGN=target/release/optimal-boot-sign
ST="python3 -I scripts/bootstate.py"
D=$OUT/slots
mkdir -p "$D"
# $D holds the shared image and the logs; $W what one case changes, so cases
# can run side by side.
W=$D
QEMU_MORE=()
JOBS=$(nproc)
slot_free() { while [ "$(jobs -rp | wc -l)" -ge "$JOBS" ]; do wait -n; done; }

export OB_REVISION=5 OB_EXPECT_CMDLINE="conformance case=slots" OB_EXPECT_MODULES=0
scripts/build-conformance.sh "$OUT/conformance-slots" || exit 1
cargo build -q --release -p optimal-boot-quirk --target x86_64-unknown-uefi || exit 1
QUIRK_EFI=$PWD/target/x86_64-unknown-uefi/release/optimal-boot-quirk.efi

# put_config <esp> <directory name> <svn> <kernel sha512>: a signed config.
put_config() {
    local conf="$W/$2.conf"
    printf 'optimal-boot-config 2\nsvn %s\ntimeout 0\n%sentry optimal\n  title %s\n  kernel /EFI/optimal/%s/optimal-kernel sha512:%s\n  cmdline %s\n' \
        "$3" "${REPORT_PCRS:+report-pcrs on$'\n'}" "$2" "$2" "$4" "$OB_EXPECT_CMDLINE" > "$conf"
    [ -z "${SAFE_ENTRY:-}" ] || printf 'entry safe\n  title %s in safe mode\n  kernel /EFI/optimal/%s/optimal-kernel sha512:%s\n  cmdline %s optimal.safe=1\n' \
        "$2" "$2" "$4" "$OB_EXPECT_CMDLINE" >> "$conf"
    "$SIGN" sign "$OUT/keys/config.secret" "$conf"
    mcopy -o -i "$1" "$conf" "::EFI/optimal/$2/optimal-boot.conf"
    mcopy -o -i "$1" "$conf.sig" "::EFI/optimal/$2/optimal-boot.conf.sig"
}
# replay <config> <kernel>: PCR 8 and PCR 9 after booting them.
replay() {
    python3 -I - "$1" "$2" "$OUT/keys/config.pub" "$(sed -n 's/^loader //p' svn.txt)" "$OB_EXPECT_CMDLINE" <<'PY'
import hashlib, sys
conf, kernel, pub, lsvn, cmdline = sys.argv[1:]
key = next(l.strip() for l in open(pub) if l.strip() and not l.startswith('#'))
kid = hashlib.sha256(bytes.fromhex(key)).hexdigest()
def ext(pcr, data):
    return hashlib.sha256(pcr + hashlib.sha256(data).digest()).digest()
p8 = ext(bytes(32), f"optimal-boot svn loader={lsvn} config-key={kid}".encode())
p8 = ext(p8, open(conf, 'rb').read())
p8 = ext(p8, f"optimal-boot entry optimal cmdline {cmdline}".encode())
print(p8.hex(), ext(bytes(32), open(kernel, 'rb').read()).hex())
PY
}
# newer <directory name> <svn>: this case's image has it at another SVN.
newer() { put_config "$W/case.img@@1M" "$1" "$2" "$("$SIGN" hash "$OUT/conformance-slots")"; }
# floor_is <log name> <config svn> <floor> <rule text>
floor_is() {
    grep -aq "^SVN: loader [0-9]*, config $2, floor $3 ($4" "$D/$1.log" \
        || { echo "  $(grep -a '^SVN:' "$D/$1.log")"; echo "  wanted: config $2, floor $3 ($4"; return 1; }
}

# The image: build-images.sh makes the loader, keys and a /boot config; the
# slot directories are added here.
build_image() {
    KERNEL="$OUT/conformance-slots" CMDLINE="$OB_EXPECT_CMDLINE" scripts/build-images.sh >/dev/null || return 1
    cp "$OUT/disk.img" "$D/base.img"
    local esp="$D/base.img@@1M" hash
    hash=$("$SIGN" hash "$OUT/conformance-slots")
    mmd -i "$esp" ::EFI/optimal
    for dir in slot-a:3 slot-b:3 recovery-1:2 recovery-2:3; do
        local name=${dir%%:*} svn=${dir##*:}
        mmd -i "$esp" "::EFI/optimal/$name"
        mcopy -i "$esp" "$OUT/conformance-slots" "::EFI/optimal/$name/optimal-kernel"
        put_config "$esp" "$name" "$svn" "$hash"
    done
}

# damage <directory name> <svn>: its config names a kernel hash that does
# not match.
damage() { put_config "$W/case.img@@1M" "$1" "$2" "$(printf '%0128d' 0)"; }
# press <log name> <key...>: once the menu shows, sends keys through QEMU's
# monitor ($W/mon).
press() {
    python3 -I - "$W/mon" "$D/$1.log" "${@:2}" <<'PY'
import socket, sys, time
mon, log, *keys = sys.argv[1:]
for _ in range(1200):
    try:
        if b"any key stops" in open(log, "rb").read():
            break
    except FileNotFoundError:
        pass
    time.sleep(0.1)
s = socket.socket(socket.AF_UNIX)
s.connect(mon)
for k in keys:
    s.sendall(f"sendkey {k}\n".encode())
    time.sleep(0.5)
s.close()
PY
}
# loaders: this case's image has both loader copies, A first and B next.
loaders() {
    local esp="$W/case.img@@1M"
    mcopy -o -i "$esp" ::EFI/BOOT/BOOTX64.EFI "$W/loader.efi"
    mmd -i "$esp" ::EFI/optimal/loader-a ::EFI/optimal/loader-b
    mcopy -i "$esp" "$W/loader.efi" ::EFI/optimal/loader-a/optimal-boot.efi
    mcopy -i "$esp" "$W/loader.efi" ::EFI/optimal/loader-b/optimal-boot.efi
    set_state 1 9 A 3 3 g -
    $ST loaders "$W/vars.fd" "$W/vars.fd" A B
}
# ran <log name> <copy>: that loader copy ran, told the kernel so, booted
# slot A and changed no state; BootOrder is still A alone, BootNext is used.
ran() {
    local vars
    vars=$($ST boot-vars "$W/vars.fd")
    grep -aqx "OPTIMAL-CONFORMANCE: loader copy $2" "$D/$1.log" \
        || { echo "  $(grep -a 'loader copy' "$D/$1.log"), wanted $2"; return 1; }
    [ "$vars" = "order A next -" ] || { echo "  boot variables: $vars"; return 1; }
    expect "$1" "A (marked good;" slot-a "A reason good state version 9 tries left 3" \
        && state_is "OptimalBootState1 9 A 3 3 g -|OptimalBootState2 missing"
}
# raise_due [<state args>]: every image at SVN 3, the floor variable at 2 and
# a request for 3 in the state.
raise_due() {
    newer recovery-1 3
    if [ $# = 0 ]; then set -- 1 9 A 3 3 g g 3; fi
    set_state "$@" && $ST floor "$W/vars.fd" "$W/vars.fd" 2
}
# floor_left <log name> <variable> <told>: the floor variable afterwards, and
# the stored floor the kernel was told.
floor_left() {
    local got
    got=$($ST get-floor "$W/vars.fd")
    [ "$got" = "$2" ] || { echo "  floor variable: $got, wanted $2"; return 1; }
    grep -aqx "OPTIMAL-CONFORMANCE: stored floor $3" <(tr -d '\r' < "$D/$1.log") \
        || { echo "  $(grep -a 'stored floor' "$D/$1.log"), wanted $3"; return 1; }
}
# with_tpm <command...>: runs it with a fresh swtpm on the machine.
with_tpm() {
    local tpm pid ok
    tpm=$(mktemp -d)
    swtpm socket --tpmstate dir="$tpm" --ctrl type=unixio,path="$tpm/sock" --tpm2 &
    pid=$!
    sleep 1
    QEMU_MORE=(-chardev socket,id=chrtpm,path="$tpm/sock" -tpmdev emulator,id=tpm0,chardev=chrtpm -device tpm-tis,tpmdev=tpm0)
    "$@"; ok=$?
    kill "$pid" 2>/dev/null; wait "$pid" 2>/dev/null; rm -rf "$tpm"
    return $ok
}
# tear <directory name>: its config no longer matches its signature.
tear() {
    sed "s/title $1/title torn/" "$D/$1.conf" > "$W/torn.conf"
    mcopy -o -i "$W/case.img@@1M" "$W/torn.conf" "::EFI/optimal/$1/optimal-boot.conf"
}

# boot <name>: one boot with the current $W/vars.fd; prints the Slot line.
boot() {
    local log="$D/$1.log"
    scripts/run-qemu.sh "$log" 180 -machine q35 -m 512M \
        -drive if=pflash,format=raw,unit=0,readonly=on,file="$CODE" \
        -drive if=pflash,format=raw,unit=1,file="$W/vars.fd" \
        -drive format=raw,file="$W/case.img" "${QEMU_MORE[@]}"
    if ! grep -aq "OPTIMAL-CONFORMANCE: PASS" "$log"; then
        echo "  boot $1 did not pass:"; grep -a "^Slot\|^Config\|FATAL\|^FAIL" "$log" | head -5
        return 1
    fi
    grep -a "^Slot:\|^Config:" "$log" | sed 's/^/  /'
}

# expect <log name> <Slot line prefix> <config dir> <boot slot response>
# The last is what the kernel was handed (Optimal Boot's boot slot request,
# as the conformance kernel prints it): slot, reason, state version, tries.
expect() {
    grep -aqF "Slot: $2" "$D/$1.log" && grep -aqF "Config: /EFI/optimal/$3/optimal-boot.conf" "$D/$1.log" \
        && { grep -aqxF "OPTIMAL-CONFORMANCE: boot slot $4" <(tr -d '\r' < "$D/$1.log") \
             || { echo "  kernel was told: $(grep -a 'boot slot' "$D/$1.log" | tr -d '\r')"; echo "  wanted: boot slot $4"; return 1; }; }
}

# state_is <wanted `get` output, two lines joined with |>
state_is() {
    local got
    got=$($ST get "$W/vars.fd" | tr '\n' '|')
    [ "$got" = "$1|" ] || { echo "  state: $got"; echo "  wanted: $1|"; return 1; }
}

fresh() { cp "${BASE:-$D/base.img}" "$W/case.img"; cp "$VARS_TEMPLATE" "$W/vars.fd"; }
set_state() { $ST set "$W/vars.fd" "$W/vars.fd" "$@"; }
# refuse_writes: boot this case through the quirk injector with setvar-fail.
refuse_writes() {
    local esp="$W/case.img@@1M"
    printf 'setvar-fail\n' > "$W/QUIRKS.TXT"
    mmove -i "$esp" ::EFI/BOOT/BOOTX64.EFI ::EFI/BOOT/NEXT.EFI \
        && mcopy -i "$esp" "$QUIRK_EFI" ::EFI/BOOT/BOOTX64.EFI \
        && mcopy -i "$esp" "$W/QUIRKS.TXT" ::EFI/BOOT/QUIRKS.TXT
}
# refused <log name>: the injector refused at least one write, so the case
# really ran with a failing SetVariable.
refused() {
    grep -aq "^OPTIMAL-QUIRK: applied: setvar-fail" "$D/$1.log" \
        && grep -aq "^OPTIMAL-QUIRK: detail: [1-9][0-9]* SetVariable calls refused" "$D/$1.log" \
        && grep -aqF "Slot: WARNING: the loader state could not be written" "$D/$1.log"
}

one() {
    fresh
    case "$1" in
        no-state)
            boot no-state && expect no-state "A (on trial; tries left A 2 B 3; state version 1)" slot-a \
                "A reason trial state version 1 tries left 2" \
                && state_is "OptimalBootState1 1 A 2 3 - -|OptimalBootState2 missing" ;;
        good)
            set_state 1 9 A 3 3 g - && boot good && expect good "A (marked good;" slot-a \
                "A reason good state version 9 tries left 3" \
                && state_is "OptimalBootState1 9 A 3 3 g -|OptimalBootState2 missing" ;;
        trial-fallback)
            set_state 1 4 B 3 3 g - || return 1
            for i in 1 2 3; do
                boot "trial-$i" && expect "trial-$i" "B (on trial; tries left A 3 B $((3 - i));" slot-b \
                "B reason trial state version $((4 + i)) tries left $((3 - i))" || return 1
            done
            boot trial-4 && expect trial-4 "A (the active slot was bad or out of tries;" slot-a \
                "A reason fallback state version 8 tries left 3" \
                && state_is "OptimalBootState1 8 A 3 0 g -|OptimalBootState2 7 B 3 0 g -" ;;
        bad-flag)
            set_state 1 4 B 3 3 g gb && boot bad-flag && expect bad-flag "A (the active slot was bad or out of tries;" slot-a \
                "A reason fallback state version 5 tries left 3" \
                && state_is "OptimalBootState1 4 B 3 3 g gb|OptimalBootState2 5 A 3 3 g gb" ;;
        both-failed)
            set_state 1 4 A 3 3 gb gb && boot both-failed \
                && expect both-failed "recovery (both slots are bad or out of tries)" recovery-2 \
                "recovery-2 reason both-failed state version 4 tries left 0" \
                && grep -aq "^SVN: loader [0-9]*, config 3, floor 3 " "$D/both-failed.log" \
                && state_is "OptimalBootState1 4 A 3 3 gb gb|OptimalBootState2 missing" ;;
        recovery-torn)
            tear recovery-2
            set_state 1 4 A 0 0 - - && boot recovery-torn \
                && expect recovery-torn "recovery (both slots are bad or out of tries)" recovery-1 \
                "recovery-1 reason both-failed state version 4 tries left 0" \
                && grep -aq "^SVN: loader [0-9]*, config 2, floor 2 " "$D/recovery-torn.log" ;;
        torn-second)
            set_state 1 6 A 3 3 - - && $ST raw "$W/vars.fd" "$W/vars.fd" 2 "4f505442535430310700" \
                && boot torn-second && expect torn-second "A (on trial; tries left A 2 B 3; state version 7)" slot-a \
                "A reason trial state version 7 tries left 2" \
                && state_is "OptimalBootState1 6 A 3 3 - -|OptimalBootState2 7 A 2 3 - -" ;;
        newer-second)
            set_state 1 6 A 3 3 g - && set_state 2 7 B 3 1 g - \
                && boot newer-second && expect newer-second "B (on trial; tries left A 3 B 0; state version 8)" slot-b \
                "B reason trial state version 8 tries left 0" \
                && state_is "OptimalBootState1 8 B 3 0 g -|OptimalBootState2 7 B 3 1 g -" ;;
        write-fails)
            set_state 1 4 B 2 3 g - && refuse_writes && boot write-fails && refused write-fails \
                && expect write-fails "A (the state write failed; tries left A 2 B 3; state version 4)" slot-a \
                "A reason write-failed state version 4 tries left 2" \
                && state_is "OptimalBootState1 4 B 2 3 g -|OptimalBootState2 missing" ;;
        write-fails-new)
            refuse_writes && boot write-fails-new && refused write-fails-new \
                && expect write-fails-new "recovery (the state write failed)" recovery-2 \
                "recovery-2 reason write-failed state version 0 tries left 0" \
                && state_is "OptimalBootState1 missing|OptimalBootState2 missing" ;;
        newer-slot)
            newer slot-b 4; set_state 1 9 A 3 3 g - && boot newer-slot \
                && expect newer-slot "B (newer than the first choice, which is below the floor; tries left A 3 B 2; state version 10)" slot-b \
                "B reason newer state version 10 tries left 2" \
                && floor_is newer-slot 4 4 "the newest config present" \
                && state_is "OptimalBootState1 9 A 3 3 g -|OptimalBootState2 10 B 3 2 g -" ;;
        newer-spent)
            newer slot-b 4; set_state 1 9 B 3 0 g - && boot newer-spent \
                && expect newer-spent "A (the active slot was bad or out of tries;" slot-a \
                "A reason fallback state version 10 tries left 3" \
                && floor_is newer-spent 3 3 "the newest config present" \
                && state_is "OptimalBootState1 9 B 3 0 g -|OptimalBootState2 10 A 3 0 g -" ;;
        newer-torn)
            put_config "$W/case.img@@1M" slot-b 4 "$(printf '%0128d' 0)"; set_state 1 9 A 3 3 g - \
                && boot newer-torn && expect newer-torn "A (marked good;" slot-a \
                "A reason good state version 9 tries left 3" \
                && floor_is newer-torn 3 3 "the newest config present" \
                && state_is "OptimalBootState1 9 A 3 3 g -|OptimalBootState2 missing" ;;
        newer-recovery)
            newer recovery-2 5; set_state 1 9 A 3 3 g - && boot newer-recovery \
                && expect newer-recovery "recovery (newer than the first choice, which is below the floor)" recovery-2 \
                "recovery-2 reason newer state version 9 tries left 0" \
                && floor_is newer-recovery 5 5 "the newest config present" \
                && state_is "OptimalBootState1 9 A 3 3 g -|OptimalBootState2 missing" ;;
        newer-both)
            newer slot-b 4; set_state 1 9 A 3 3 - - && boot newer-both \
                && expect newer-both "B (newer than the first choice, which is below the floor; tries left A 3 B 2; state version 11)" slot-b \
                "B reason newer state version 11 tries left 2" \
                && state_is "OptimalBootState1 11 B 3 2 - -|OptimalBootState2 10 A 2 3 - -" ;;
        newer-refused)
            newer slot-b 4; set_state 1 9 A 3 3 g - && refuse_writes && boot newer-refused \
                && refused newer-refused && expect newer-refused "A (marked good;" slot-a \
                "A reason good state version 9 tries left 3" \
                && floor_is newer-refused 3 3 "the newest config present" \
                && state_is "OptimalBootState1 9 A 3 3 g -|OptimalBootState2 missing" ;;
        newer-variable)
            newer slot-b 4; set_state 1 9 A 3 3 g - && $ST floor "$W/vars.fd" "$W/vars.fd" 3 \
                && boot newer-variable && expect newer-variable "A (marked good;" slot-a \
                "A reason good state version 9 tries left 3" \
                && floor_is newer-variable 3 3 "the floor variable" \
                && state_is "OptimalBootState1 9 A 3 3 g -|OptimalBootState2 missing" ;;
        bad-config)
            tear slot-a; set_state 1 9 A 3 3 g g && boot bad-config \
                && expect bad-config "B (the first choice could not boot; tries left A 3 B 3; state version 9)" slot-b \
                "B reason unusable state version 9 tries left 3" \
                && grep -aqF "Image: WARNING: /EFI/optimal/slot-a/optimal-boot.conf: config signature is invalid" "$D/bad-config.log" \
                && state_is "OptimalBootState1 9 A 3 3 g g|OptimalBootState2 missing" ;;
        bad-kernel)
            damage slot-a 3; set_state 1 9 A 3 3 g - && boot bad-kernel \
                && expect bad-kernel "B (the first choice could not boot; tries left A 3 B 2; state version 10)" slot-b \
                "B reason unusable state version 10 tries left 2" \
                && grep -aqF "Image: WARNING: /EFI/optimal/slot-a/optimal-kernel: SHA-512 does not match" "$D/bad-kernel.log" \
                && state_is "OptimalBootState1 9 A 3 3 g -|OptimalBootState2 10 B 3 2 g -" ;;
        bad-trial)
            damage slot-a 3; set_state 1 9 A 3 3 - g && boot bad-trial \
                && expect bad-trial "B (the first choice could not boot; tries left A 2 B 3; state version 10)" slot-b \
                "B reason unusable state version 10 tries left 3" \
                && state_is "OptimalBootState1 9 A 3 3 - g|OptimalBootState2 10 A 2 3 - g" ;;
        bad-slots)
            damage slot-a 3; damage slot-b 3; set_state 1 9 A 3 3 g g && boot bad-slots \
                && expect bad-slots "recovery (the first choice could not boot)" recovery-2 \
                "recovery-2 reason unusable state version 9 tries left 0" \
                && state_is "OptimalBootState1 9 A 3 3 g g|OptimalBootState2 missing" ;;
        bad-recovery)
            damage recovery-2 3; set_state 1 4 A 3 3 gb gb && boot bad-recovery \
                && expect bad-recovery "recovery (the first choice could not boot)" recovery-1 \
                "recovery-1 reason unusable state version 4 tries left 0" \
                && floor_is bad-recovery 2 2 "the newest config present" ;;
        below-floor)
            newer slot-a 2; newer recovery-2 5; set_state 1 9 A 3 3 g g && $ST floor "$W/vars.fd" "$W/vars.fd" 3 \
                && boot below-floor && expect below-floor "B (the first choice could not boot;" slot-b \
                "B reason unusable state version 9 tries left 3" \
                && grep -aqF "Image: WARNING: /EFI/optimal/slot-a/optimal-boot.conf: config SVN 2 is below the floor 3 (the floor variable)" "$D/below-floor.log" \
                && floor_is below-floor 3 3 "the floor variable" ;;
        bad-all)
            damage slot-a 3; damage slot-b 3; damage recovery-1 2; damage recovery-2 3
            set_state 1 9 A 3 3 g g && ! boot bad-all >/dev/null \
                && grep -aqF "OPTIMAL-BOOT: FATAL: /EFI/optimal/slot-a/optimal-kernel: SHA-512 does not match" "$D/bad-all.log" \
                && ! grep -aq "OPTIMAL-CONFORMANCE" "$D/bad-all.log" ;;
        bad-measured)
            tear slot-a; REPORT_PCRS=1 newer slot-b 3; set_state 1 9 A 3 3 g g || return 1
            local ok=0 want got
            with_tpm boot bad-measured && expect bad-measured "B (the first choice could not boot;" slot-b \
                "B reason unusable state version 9 tries left 3" && ok=1
            want=$(replay "$W/slot-b.conf" "$OUT/conformance-slots")
            got=$(grep -a "^OPTIMAL-BOOT: PCR[89] sha256 " "$D/bad-measured.log" | awk '{print $4}' | tr '\n' ' ')
            [ "$got" = "$want " ] || { echo "  PCR 8 and 9: $got"; echo "  replay:      $want"; ok=0; }
            [ $ok = 1 ] ;;
        safe-offered)
            SAFE_ENTRY=1 newer slot-a 3; set_state 1 9 A 2 3 - g && boot safe-offered \
                && expect safe-offered "A (on trial; tries left A 1 B 3; state version 10)" slot-a \
                "A reason trial state version 10 tries left 1" \
                && grep -aqF 'If this one fails too, choose "slot-a in safe mode".' "$D/safe-offered.log" \
                && grep -aqx "Booting: slot-a" "$D/safe-offered.log" \
                && state_is "OptimalBootState1 9 A 2 3 - g|OptimalBootState2 10 A 1 3 - g" ;;
        safe-chosen)
            SAFE_ENTRY=1 newer slot-a 3; set_state 1 9 A 2 3 - g || return 1
            QEMU_MORE=(-monitor "unix:$W/mon,server,nowait")
            rm -f "$D/safe-chosen.log"
            press safe-chosen down ret &
            boot safe-chosen && expect safe-chosen "safe mode uses no try; tries left A 2 B 3; state version 11" slot-a \
                "A reason trial state version 11 tries left 2" \
                && grep -aqx "Booting: slot-a in safe mode" "$D/safe-chosen.log" \
                && grep -aq "^info cmdline: .* optimal.safe=1" "$D/safe-chosen.log" \
                && state_is "OptimalBootState1 11 A 2 3 - g|OptimalBootState2 10 A 1 3 - g" ;;
        safe-not-due)
            SAFE_ENTRY=1 newer slot-a 3; set_state 1 9 A 3 3 g - && boot safe-not-due \
                && expect safe-not-due "A (marked good;" slot-a "A reason good state version 9 tries left 3" \
                && ! grep -aq "any key stops" "$D/safe-not-due.log" ;;
        loader-trial)
            loaders && boot loader-trial && ran loader-trial B \
                && boot loader-trial-2 && ran loader-trial-2 A ;;
        loader-hang)
            loaders || return 1
            printf 'hang\n' > "$W/QUIRKS.TXT"
            mcopy -o -i "$W/case.img@@1M" "$QUIRK_EFI" ::EFI/optimal/loader-b/optimal-boot.efi
            mcopy -i "$W/case.img@@1M" "$W/loader.efi" ::EFI/BOOT/NEXT.EFI
            mcopy -i "$W/case.img@@1M" "$W/QUIRKS.TXT" ::EFI/BOOT/QUIRKS.TXT
            ! boot loader-hang >/dev/null \
                && grep -aq "^OPTIMAL-QUIRK: hanging after ExitBootServices" "$D/loader-hang.log" \
                && boot loader-hang-2 && ran loader-hang-2 A ;;
        loader-torn)
            loaders && head -c 60000 "$W/loader.efi" > "$W/torn.efi" \
                && mcopy -o -i "$W/case.img@@1M" "$W/torn.efi" ::EFI/optimal/loader-b/optimal-boot.efi \
                && boot loader-torn && ran loader-torn A ;;
        loader-lost)
            loaders && mdeltree -i "$W/case.img@@1M" ::EFI/optimal/loader-a ::EFI/optimal/loader-b \
                && boot loader-lost \
                && grep -aqx "OPTIMAL-CONFORMANCE: loader copy fallback" "$D/loader-lost.log" \
                && expect loader-lost "A (marked good;" slot-a "A reason good state version 9 tries left 3" ;;
        raise)
            raise_due && boot raise && expect raise "A (marked good;" slot-a "A reason good state version 10 tries left 3" \
                && floor_is raise 3 2 "the floor variable" && grep -aqx "Floor: raised to 3" "$D/raise.log" \
                && floor_left raise 3 3 \
                && state_is "OptimalBootState1 9 A 3 3 g g commit 3|OptimalBootState2 10 A 3 3 g g" \
                && boot raise-2 && floor_is raise-2 3 3 "the floor variable" && floor_left raise-2 3 3 \
                && state_is "OptimalBootState1 9 A 3 3 g g commit 3|OptimalBootState2 10 A 3 3 g g" ;;
        raise-first)
            newer recovery-1 3; set_state 1 9 A 3 3 g g 3 && boot raise-first && floor_left raise-first 3 3 \
                && state_is "OptimalBootState1 9 A 3 3 g g commit 3|OptimalBootState2 10 A 3 3 g g" ;;
        raise-trial)
            raise_due 1 9 B 3 3 g - 3 && boot raise-trial \
                && expect raise-trial "B (on trial; tries left A 3 B 2; state version 10)" slot-b \
                "B reason trial state version 11 tries left 2" && floor_left raise-trial 3 3 \
                && state_is "OptimalBootState1 11 B 3 2 g -|OptimalBootState2 10 B 3 2 g - commit 3" ;;
        raise-old)
            raise_due && newer recovery-1 2 && boot raise-old && floor_left raise-old 2 2 \
                && grep -aq "^Floor: WARNING: not raised to 3" "$D/raise-old.log" \
                && state_is "OptimalBootState1 9 A 3 3 g g commit 3|OptimalBootState2 10 A 3 3 g g" ;;
        raise-torn)
            raise_due && tear recovery-2 && boot raise-torn && floor_left raise-torn 2 2 \
                && state_is "OptimalBootState1 9 A 3 3 g g commit 3|OptimalBootState2 10 A 3 3 g g" ;;
        raise-done)
            raise_due && $ST floor "$W/vars.fd" "$W/vars.fd" 3 && boot raise-done && floor_left raise-done 3 3 \
                && ! grep -aq "^Floor:" "$D/raise-done.log" \
                && state_is "OptimalBootState1 9 A 3 3 g g commit 3|OptimalBootState2 10 A 3 3 g g" ;;
        raise-planted)
            raise_due && $ST floor "$W/vars.fd" "$W/vars.fd" 9 7 && boot raise-planted && floor_left raise-planted 3 3 \
                && state_is "OptimalBootState1 9 A 3 3 g g commit 3|OptimalBootState2 10 A 3 3 g g" ;;
        raise-refused)
            raise_due && refuse_writes && boot raise-refused && floor_left raise-refused 2 2 \
                && grep -aq "^OPTIMAL-QUIRK: detail: [1-9][0-9]* SetVariable calls refused" "$D/raise-refused.log" \
                && grep -aq "^Floor: WARNING: the floor variable could not be written" "$D/raise-refused.log" \
                && expect raise-refused "A (marked good;" slot-a "A reason good state version 9 tries left 3" \
                && state_is "OptimalBootState1 9 A 3 3 g g commit 3|OptimalBootState2 missing" ;;
        raise-resume)
            raise_due 1 9 A 3 3 g g 3 B && boot raise-resume && floor_left raise-resume 2 2 \
                && expect raise-resume "B (resuming its hibernation image;" slot-b "B reason resume state version 9 tries left 3" \
                && state_is "OptimalBootState1 9 A 3 3 g g commit 3 resume B|OptimalBootState2 missing" ;;
        raise-safe)
            SAFE_ENTRY=1 newer slot-a 3; raise_due 1 9 A 2 3 - g 3 || return 1
            QEMU_MORE=(-monitor "unix:$W/mon,server,nowait")
            rm -f "$D/raise-safe.log"
            press raise-safe down ret &
            boot raise-safe && grep -aqx "Booting: slot-a in safe mode" "$D/raise-safe.log" && floor_left raise-safe 2 2 \
                && state_is "OptimalBootState1 11 A 2 3 - g commit 3|OptimalBootState2 10 A 1 3 - g commit 3" ;;
        raise-tpm)
            raise_due && with_tpm boot raise-tpm && floor_left raise-tpm 2 0 \
                && state_is "OptimalBootState1 9 A 3 3 g g commit 3|OptimalBootState2 missing" ;;
        *) echo "unknown case $1"; return 2 ;;
    esac
}

build_image || { echo "image build failed"; exit 1; }
status=0
for c in $cases; do
    [ "$c" = mutants ] && continue
    slot_free
    (
        W=$D/run-$c; mkdir -p "$W"
        if one "$c" >"$W/out" 2>&1; then echo "slots $c: ok"; else echo "slots $c: WRONG"; fi >>"$W/out"
        rm -f "$W/case.img"
    ) &
done
wait
for c in $cases; do
    [ "$c" = mutants ] && continue
    cat "$D/run-$c/out"
    grep -qx "slots $c: ok" "$D/run-$c/out" || status=1
done

if [[ " $cases " == *" mutants "* ]]; then
    L=loader/src/slots.rs
    C=core/src/bootstate.rs
    # name # file # perl substitution # case that must fail
    MUTANTS=(
      "no-try-used#$C#s/next\.tries\[i\] -= 1;//#trial-fallback"
      "write-skipped#$L#s/\} if !write_var\(next, &w\.encode\(\)\) => \{/} if false => {/#no-state"
      "write-same-var#$L#s/if !write_var\(next, /if !write_var(next.other(), /#torn-second"
      "bad-ignored#$C#s/!self\.bad\[i\] && //#bad-flag"
      "no-recovery-pick#loader/src/boot.rs#s/if best\.as_ref\(\)\.is_none_or\(\|b\| p\.cfg\.svn > b\.cfg\.svn\)/if best.is_none()/#both-failed"
      "write-fail-ignored#$L#s/let t = bootstate::on_write_failed\(&state\);/let t = d.target;/#write-fails"
      "slot-copy-ignored#loader/src/boot.rs#s/chosen\.booted\(dir_index\)/chosen.booted(0)/#both-failed"
      "slot-written-ignored#$C#s/let now = written\.unwrap_or\(\*old\);/let now = *old;/#no-state"
      "newer-not-counted#loader/src/boot.rs#s/if svn::counts_configs\(authority\)/if false/#newer-slot"
      "newer-always#loader/src/boot.rs#s/if svn::counts_configs\(authority\)/if true/#newer-variable"
      "newer-unverified#loader/src/boot.rs#s/\.filter\(\|\(_, p\)\| p\.files_match\(vol\)\)//#newer-torn"
      "newer-spent-counted#$L#s/if bootstate::countable\(&d\.state, s, d\.why\.is_some\(\)\)/if true/;s/bootstate::redirect\(old, stored\.version, s\)\?/(State { active: s, ..stored }, None::<State>)/#newer-spent"
      "newer-same-var#$L#s/d\.next\.other\(\)/d.next/#newer-both"
      "newer-write-ignored#$L#s/&& !write_var\(next, &w\.encode\(\)\)/&& !write_var(next, &w.encode()) \&\& false/#newer-refused"
      "newer-no-recovery#$L#s/out\.extend\(\[Place::Recovery\(0\), Place::Recovery\(1\)\]\);//#newer-recovery"
      "bad-try-returned#$L#s/if why == Why::Newer \{ &d\.state \} else \{ &stored \}/\&d.state/#bad-trial"
      "bad-recovery-first#loader/src/boot.rs#s/slots_first && matches/false \&\& matches/#below-floor"
      "bad-stops#loader/src/boot.rs#s/, authority, None, &failed\) else/, authority, Some(u64::MAX), \&failed) else/#bad-config"
      "bad-floor-skipped#loader/src/boot.rs#s/if !svn::admits\(floor, cfg\.svn\)/if false/#below-floor"
      "safe-uses-a-try#loader/src/boot.rs#s/if entry\.is_safe\(\)/if false/#safe-chosen"
      "safe-same-var#$L#s/let to = d\.next\.other\(\)/let to = d.next/#safe-chosen"
      "safe-never-offered#$C#s/before\.tries\[i\] < MAX_TRIES/false/#safe-offered"
      "safe-always-offered#loader/src/boot.rs#s/chosen\.after_failure\(\)/true/#safe-not-due"
      "loader-copy-not-told#loader/src/boot.rs#s/boot_slot\.loader_copy = loader_copy;/let _ = \&mut boot_slot;/#loader-trial"
      "loader-copies-swapped#core/src/devpath.rs#s/loader-a\" => lp::LOADER_COPY_A/loader-a\" => lp::LOADER_COPY_B/#loader-trial"
      "raise-unchecked#core/src/floorvar.rs#s/if images\.iter\(\)\.all\(/if true || images.iter().all(/#raise-old"
      "raise-unsigned-counts#core/src/floorvar.rs#s/i\.is_some_and\(\|svn\| svn >= n\)\) \{\n        Raise/i.is_none_or(|svn| svn >= n)) {\n        Raise/#raise-torn"
      "raise-not-cleared#loader/src/boot.rs#s/(raised to \{n\}\"\);\n\s*)chosen\.clear_request\(\);/\$1/#raise"
      "raise-same-var#$L#s/(fn clear_request.*?)d\.next\.other\(\)/\$1d.next/s#raise-trial"
      "raise-in-place#core/src/floorvar.rs#s/=> true,/=> false,/#raise-planted"
      "raise-on-resume#$L#s/ && d\.why != Some\(Why::Resume\)//#raise-resume"
      "raise-with-tpm#loader/src/boot.rs#s/else if tpm\.is_none\(\)/else if true/#raise-tpm"
      "raise-in-safe-mode#loader/src/boot.rs#s/(chosen\.safe_mode\(\);\n\s*)authority/\$1raise_floor(\&vol, \&mut chosen, authority)/#raise-safe"
      "raise-write-ignored#loader/src/boot.rs#s/if slots::write_floor_var\(n, replace\) && floor_variable\(false\) == raised/if slots::write_floor_var(n, replace) || true/#raise-refused"
      "raise-not-told#loader/src/boot.rs#s/boot_slot\.stored_floor = svn::stored\(authority\);//#raise"
      "first-wins#$C#s/\(Some\(a\), Some\(b\)\) if b\.version > a\.version => \(b, Var::First\),//#newer-second"
    )
    backup=$(mktemp -d)
    cp "$L" "$C" loader/src/boot.rs core/src/devpath.rs core/src/floorvar.rs "$backup/"
    restore() { cp "$backup/slots.rs" "$L"; cp "$backup/bootstate.rs" "$C"; cp "$backup/boot.rs" loader/src/boot.rs; cp "$backup/devpath.rs" core/src/devpath.rs; cp "$backup/floorvar.rs" core/src/floorvar.rs; }
    trap 'restore; rm -rf "$backup"' EXIT
    booted=()
    rm -rf "$D"/mutant-*
    for m in "${MUTANTS[@]}"; do
        IFS='#' read -r name file sub case_name <<<"$m"
        restore
        perl -0pi -e "$sub" "$file"
        if cmp -s "$file" "$backup/$(basename "$file")"; then
            echo "mutant $name: STALE (its substitution no longer matches $file)"; status=1; continue
        fi
        if ! build_image >"$D/mutant-$name.out" 2>&1; then
            echo "mutant $name: did not build, so it proves nothing"; status=1; continue
        fi
        # Builds share cargo's target directory, so they go one at a time;
        # the boots run side by side, each with its own image and logs.
        mkdir -p "$D/mutant-$name"
        mv "$D/base.img" "$D/mutant-$name/base.img"
        slot_free
        (
            log=$D/mutant-$name.out
            D=$D/mutant-$name; W=$D
            if one "$case_name" >>"$log" 2>&1; then echo survived; else echo killed; fi > "$D/result"
            rm -f "$D/case.img" "$D/base.img"
        ) &
        booted+=("$name#$case_name")
    done
    wait
    for m in "${booted[@]}"; do
        IFS='#' read -r name case_name <<<"$m"
        if grep -qx killed "$D/mutant-$name/result"; then
            echo "mutant $name: killed by $case_name"
        else
            echo "mutant $name: SURVIVED ($case_name still passes)"; status=1
        fi
    done
    restore
fi
exit $status
