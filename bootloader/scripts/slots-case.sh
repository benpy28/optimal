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
# Then the mutants: one-line breaks the cases must catch.
set -uo pipefail
cd "$(dirname "$0")/.."
OUT=$(mkdir -p ../build/ob && cd ../build/ob && pwd)
CODE=${OVMF_CODE:-/usr/share/OVMF/OVMF_CODE_4M.fd}
VARS_TEMPLATE=${OVMF_VARS_TEMPLATE:-/usr/share/OVMF/OVMF_VARS_4M.fd}
ALL="no-state good trial-fallback bad-flag both-failed recovery-torn torn-second newer-second write-fails write-fails-new"
cases="${*:-$ALL mutants}"
SIGN=target/release/optimal-boot-sign
ST="python3 -I scripts/bootstate.py"
D=$OUT/slots
mkdir -p "$D"

export OB_REVISION=5 OB_EXPECT_CMDLINE="conformance case=slots" OB_EXPECT_MODULES=0
scripts/build-conformance.sh "$OUT/conformance-slots" || exit 1
cargo build -q --release -p optimal-boot-quirk --target x86_64-unknown-uefi || exit 1
QUIRK_EFI=$PWD/target/x86_64-unknown-uefi/release/optimal-boot-quirk.efi

# The image: build-images.sh makes the loader, keys and a /boot config; the
# slot directories are added here.
build_image() {
    KERNEL="$OUT/conformance-slots" CMDLINE="$OB_EXPECT_CMDLINE" scripts/build-images.sh >/dev/null || return 1
    cp "$OUT/disk.img" "$D/base.img"
    local esp="$D/base.img@@1M" hash
    hash=$("$SIGN" hash "$OUT/conformance-slots")
    mmd -i "$esp" ::EFI/optimal
    for dir in slot-a:1 slot-b:1 recovery-1:2 recovery-2:3; do
        local name=${dir%%:*} svn=${dir##*:}
        mmd -i "$esp" "::EFI/optimal/$name"
        mcopy -i "$esp" "$OUT/conformance-slots" "::EFI/optimal/$name/optimal-kernel"
        printf 'optimal-boot-config 2\nsvn %s\ntimeout 0\nentry optimal\n  title %s\n  kernel /EFI/optimal/%s/optimal-kernel sha512:%s\n  cmdline %s\n' \
            "$svn" "$name" "$name" "$hash" "$OB_EXPECT_CMDLINE" > "$D/$name.conf"
        "$SIGN" sign "$OUT/keys/config.secret" "$D/$name.conf"
        mcopy -i "$esp" "$D/$name.conf" "::EFI/optimal/$name/optimal-boot.conf"
        mcopy -i "$esp" "$D/$name.conf.sig" "::EFI/optimal/$name/optimal-boot.conf.sig"
    done
}

# boot <name>: one boot with the current $D/vars.fd; prints the Slot line.
boot() {
    local log="$D/$1.log"
    scripts/run-qemu.sh "$log" 180 -machine q35 -m 512M \
        -drive if=pflash,format=raw,unit=0,readonly=on,file="$CODE" \
        -drive if=pflash,format=raw,unit=1,file="$D/vars.fd" \
        -drive format=raw,file="$D/case.img"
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
    got=$($ST get "$D/vars.fd" | tr '\n' '|')
    [ "$got" = "$1|" ] || { echo "  state: $got"; echo "  wanted: $1|"; return 1; }
}

fresh() { cp "$D/base.img" "$D/case.img"; cp "$VARS_TEMPLATE" "$D/vars.fd"; }
set_state() { $ST set "$D/vars.fd" "$D/vars.fd" "$@"; }
# refuse_writes: boot this case through the quirk injector with setvar-fail.
refuse_writes() {
    local esp="$D/case.img@@1M"
    printf 'setvar-fail\n' > "$D/QUIRKS.TXT"
    mmove -i "$esp" ::EFI/BOOT/BOOTX64.EFI ::EFI/BOOT/NEXT.EFI \
        && mcopy -i "$esp" "$QUIRK_EFI" ::EFI/BOOT/BOOTX64.EFI \
        && mcopy -i "$esp" "$D/QUIRKS.TXT" ::EFI/BOOT/QUIRKS.TXT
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
            sed 's/title recovery-2/title recovery-X/' "$D/recovery-2.conf" > "$D/torn.conf"
            mcopy -o -i "$D/case.img@@1M" "$D/torn.conf" ::EFI/optimal/recovery-2/optimal-boot.conf
            set_state 1 4 A 0 0 - - && boot recovery-torn \
                && expect recovery-torn "recovery (both slots are bad or out of tries)" recovery-1 \
                "recovery-1 reason both-failed state version 4 tries left 0" \
                && grep -aq "^SVN: loader [0-9]*, config 2, floor 2 " "$D/recovery-torn.log" ;;
        torn-second)
            set_state 1 6 A 3 3 - - && $ST raw "$D/vars.fd" "$D/vars.fd" 2 "4f505442535430310700" \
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
        *) echo "unknown case $1"; return 2 ;;
    esac
}

build_image || { echo "image build failed"; exit 1; }
status=0
for c in $cases; do
    [ "$c" = mutants ] && continue
    if one "$c"; then echo "slots $c: ok"; else echo "slots $c: WRONG"; status=1; fi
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
      "no-recovery-pick#loader/src/boot.rs#s/if best\.is_none_or\(\|b\| c\.svn > b\.3\)/if best.is_none()/#both-failed"
      "write-fail-ignored#$L#s/let t = bootstate::on_write_failed\(&state\);/let t = d.target;/#write-fails"
      "slot-copy-ignored#loader/src/boot.rs#s/\(chosen\.booted\)\(&chosen, dir_index\)/(chosen.booted)(&chosen, 0)/#both-failed"
      "slot-written-ignored#$C#s/let now = written\.unwrap_or\(\*old\);/let now = *old;/#no-state"
      "first-wins#$C#s/\(Some\(a\), Some\(b\)\) if b\.version > a\.version => \(b, Var::First\),//#newer-second"
    )
    backup=$(mktemp -d)
    cp "$L" "$C" loader/src/boot.rs "$backup/"
    restore() { cp "$backup/slots.rs" "$L"; cp "$backup/bootstate.rs" "$C"; cp "$backup/boot.rs" loader/src/boot.rs; }
    trap 'restore; rm -rf "$backup"' EXIT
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
        if one "$case_name" >>"$D/mutant-$name.out" 2>&1; then
            echo "mutant $name: SURVIVED ($case_name still passes)"; status=1
        else
            echo "mutant $name: killed by $case_name"
        fi
    done
    restore
fi
exit $status
