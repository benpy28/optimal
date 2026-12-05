#!/usr/bin/env bash
# svn-case.sh [case...]
# Anti-rollback (DESIGN.md, "Security version number and anti-rollback").
# Each case builds a loader and a signed config with the given SVNs and
# boots the conformance kernel on OVMF:
#
#   at-min       config SVN = the built-in minimum (svn.txt): boots
#   below-min    config SVN 0 under the built-in minimum: refused
#   raised-at    loader built with minimum 5, config 5: boots
#   raised-below loader built with minimum 5, config 4: refused
#   raised-max   loader built with minimum 5, config 2^64 - 1: boots
#   measured     swtpm attached: the first PCR 8 event is the SVN event
#                (the conformance kernel checks the log) and PCR 8 equals
#                a host replay of svn event, config, entry
#
# The TPM cases (DESIGN.md item 2, part 2) set up a swtpm with
# scripts/tpm-nv.py first. Its counter starts above 10^6 (a scratch counter
# raised that far, as an old TPM's would be), and the base is counter − 7,
# so the floor is 7 unless a case breaks something:
#
#   tpm-at          config 7: boots, floor 7 from the counter
#   tpm-below       config 6: refused
#   tpm-esp         config 9: boots, floor still 7 (the ESP never raises it)
#   tpm-under-base  base = counter + 1: read as cleared, newest config rule
#   tpm-unlocked    base never locked: read as cleared
#   tpm-cleared     no counter or base, but the loader state records an SRK
#                   name (an Optimal system had set the TPM up): cleared
#   tpm-root-srk    counter fine, root wrote a wrong SRK name into the
#                   loader state: a warning, and config 6 is still refused
#
# The B2 cases (part 3) boot without a TPM, with the floor variable
# OptimalBootFloor written into the OVMF variable store by
# scripts/bootstate.py (a second encoder of core/src/floorvar.rs), floor 7:
#
#   var-at        config 7: boots, floor 7 from the variable
#   var-below     config 6: refused
#   var-esp       config 9: boots, floor still 7
#   var-runtime   the variable has RUNTIME_ACCESS, as anything the OS
#                 creates must: ignored with a warning, newest config rule
#   var-damaged   one bit of its CRC flipped: the same
#   var-with-tpm  a TPM is present (with no counter): the variable is
#                 ignored, floor from the newest config, no warning
#
# Then the mutants: one-line breaks of the floor code that a case must
# catch. The files are restored whatever happens.
set -uo pipefail
cd "$(dirname "$0")/.."
OUT=$(mkdir -p ../build/ob && cd ../build/ob && pwd)
FW=${OVMF_CODE:-/usr/share/OVMF/OVMF_CODE_4M.fd}
ALL="at-min below-min raised-at raised-below raised-max measured tpm-at tpm-below tpm-esp tpm-under-base tpm-unlocked tpm-cleared tpm-root-srk var-at var-below var-esp var-runtime var-damaged var-with-tpm"
cases="${*:-$ALL mutants}"
SIGN=target/release/optimal-boot-sign
min=$(awk '$1 == "min-config" {print $2}' svn.txt)
loader_svn=$(awk '$1 == "loader" {print $2}' svn.txt)

export OB_REVISION=5 OB_EXPECT_CMDLINE="conformance case=svn" OB_EXPECT_MODULES=0
scripts/build-conformance.sh "$OUT/conformance-svn" || exit 1

# run <name> <loader min or ""> <config svn> <expect: boot|refuse> <floor> [tpm]
# With no counter or variable read yet, the floor is the larger of the
# built-in minimum and the newest config present (this one).
run() {
    local name="$1" lmin="$2" csvn="$3" expect="$4" floor="$5" tpm="${6:-}"
    local log="$OUT/svn-$name.log" env=() tpm_args=() tpm_pid="" tpmdir=""
    [ -n "$lmin" ] && env=(OPTIMAL_BOOT_MIN_CONFIG_SVN="$lmin")
    local extra=""
    [ -n "$tpm" ] && extra="report-pcrs on"
    if ! env "${env[@]}" KERNEL="$OUT/conformance-svn" CMDLINE="$OB_EXPECT_CMDLINE" CONFIG_SVN="$csvn" \
        CONFIG_EXTRA="$extra" scripts/build-images.sh >"$OUT/svn-$name.build" 2>&1; then
        echo "svn $name: WRONG (image build failed)"; tail -5 "$OUT/svn-$name.build"; return 1
    fi
    if [ -n "$tpm" ]; then
        tpmdir=$(mktemp -d)
        swtpm socket --tpmstate dir="$tpmdir" --ctrl type=unixio,path="$tpmdir/sock" --tpm2 &
        tpm_pid=$!
        sleep 1
        tpm_args=(-chardev socket,id=chrtpm,path="$tpmdir/sock" -tpmdev emulator,id=tpm0,chardev=chrtpm -device tpm-tis,tpmdev=tpm0)
    fi
    scripts/run-qemu.sh "$log" 180 -machine q35 -m 512M \
        -drive if=pflash,format=raw,readonly=on,file="$FW" \
        -drive format=raw,file="$OUT/disk.img" "${tpm_args[@]}"
    if [ -n "$tpm_pid" ]; then kill "$tpm_pid" 2>/dev/null; wait "$tpm_pid" 2>/dev/null; rm -rf "$tpmdir"; fi
    local ok=0
    case "$expect" in
        boot)
            grep -aq "^SVN: loader $loader_svn, config $csvn, floor $floor (" "$log" \
                && grep -aq "OPTIMAL-CONFORMANCE: PASS" "$log" && ok=1 ;;
        refuse)
            grep -aqF "OPTIMAL-BOOT: FATAL: /boot/optimal-boot.conf: config SVN $csvn is below the floor $floor (the loader's built-in minimum)" "$log" \
                && ! grep -aq "OPTIMAL-CONFORMANCE" "$log" && ok=1 ;;
    esac
    if [ $ok = 1 ] && [ -n "$tpm" ]; then
        # PCR 8 = extend(extend(extend(0, svn event), config), entry).
        want8=$(python3 -I - "$OUT/optimal-boot.conf" "$OUT/keys/config.pub" "$loader_svn" "$OB_EXPECT_CMDLINE" <<'PY'
import hashlib, sys
conf, pub, lsvn, cmdline = sys.argv[1:]
key = next(l.strip() for l in open(pub) if l.strip() and not l.startswith('#'))
kid = hashlib.sha256(bytes.fromhex(key)).hexdigest()
def ext(pcr, data):
    return hashlib.sha256(pcr + hashlib.sha256(data).digest()).digest()
p8 = ext(bytes(32), f"optimal-boot svn loader={lsvn} config-key={kid}".encode())
p8 = ext(p8, open(conf, 'rb').read())
p8 = ext(p8, f"optimal-boot entry optimal cmdline {cmdline}".encode())
print(p8.hex())
PY
)
        got8=$(grep -a "^OPTIMAL-BOOT: PCR8 sha256 " "$log" | awk '{print $4}')
        echo "  PCR 8 replay $want8, TPM ${got8:-none}"
        [ -n "$got8" ] && [ "$got8" = "$want8" ] && grep -aq "^ok tpm-svn-first" "$log" || ok=0
    fi
    if [ $ok = 1 ]; then
        echo "svn $name: ok ($expect)"
    else
        echo "svn $name: WRONG (expected: $expect)"; grep -a "^SVN\|FATAL\|^FAIL" "$log" | head -5; tail -5 "$log"
        return 1
    fi
}

VARS_TEMPLATE=${OVMF_VARS_TEMPLATE:-/usr/share/OVMF/OVMF_VARS_4M.fd}
RAISED="$OUT/svn-tpm-raised"

# A swtpm state whose counters start above 10^6, made once (about a minute).
raised_state() {
    [ -f "$RAISED/done" ] && return 0
    rm -rf "$RAISED"; mkdir -p "$RAISED"
    swtpm socket --tpmstate dir="$RAISED" --server type=unixio,path="$RAISED/srv" \
        --ctrl type=unixio,path="$RAISED/srv.ctrl" --tpm2 --flags not-need-init,startup-clear &
    local pid=$!
    sleep 0.5
    python3 -I scripts/tpm-nv.py "$RAISED/srv" raise 1000000 shutdown && touch "$RAISED/done"
    kill "$pid" 2>/dev/null; wait "$pid" 2>/dev/null
    rm -f "$RAISED/srv" "$RAISED/srv.ctrl"
    [ -f "$RAISED/done" ]
}

# run_tpm <name> <config svn> <boot|refuse> <floor> <rule text> <srk record:
#         none|good|wrong> <warning that must appear, or ""> <tpm-nv ops...>
run_tpm() {
    local name="$1" csvn="$2" expect="$3" floor="$4" rule="$5" srk="$6" warn="$7"
    shift 7
    local log="$OUT/svn-$name.log" vars=()
    if ! KERNEL="$OUT/conformance-svn" CMDLINE="$OB_EXPECT_CMDLINE" CONFIG_SVN="$csvn" \
        scripts/build-images.sh >"$OUT/svn-$name.build" 2>&1; then
        echo "svn $name: WRONG (image build failed)"; tail -5 "$OUT/svn-$name.build"; return 1
    fi
    raised_state || { echo "svn $name: WRONG (could not raise the swtpm counters)"; return 1; }
    local d; d=$(mktemp -d)
    cp "$RAISED"/* "$d/"; rm -f "$d/done"
    swtpm socket --tpmstate dir="$d" --server type=unixio,path="$d/srv" \
        --ctrl type=unixio,path="$d/srv.ctrl" --tpm2 --flags not-need-init,startup-clear &
    local pid=$!
    sleep 0.5
    python3 -I scripts/tpm-nv.py "$d/srv" "$@" shutdown >"$OUT/svn-$name.tpm" 2>&1
    local made=$?
    kill "$pid" 2>/dev/null; wait "$pid" 2>/dev/null
    if [ $made != 0 ]; then
        echo "svn $name: WRONG (tpm-nv.py failed)"; cat "$OUT/svn-$name.tpm"; rm -rf "$d"; return 1
    fi
    if [ "$srk" != none ]; then
        local srkname
        srkname=$(awk '$1 == "srk" {print $2}' "$OUT/svn-$name.tpm")
        # Without an SRK on the TPM, record some name (a fresh P-256 SRK's
        # shape); "wrong" changes its last byte.
        [ -n "$srkname" ] || srkname=000b$(printf '%064d' 1)
        if [ "$srk" = wrong ]; then
            if [ "${srkname: -2}" = 00 ]; then srkname=${srkname%??}11; else srkname=${srkname%??}00; fi
        fi
        python3 -I scripts/bootstate.py srk "$VARS_TEMPLATE" "$d/vars.fd" "$srkname" || return 1
        vars=(-drive if=pflash,format=raw,unit=1,file="$d/vars.fd")
    fi
    rm -f "$d/srv" "$d/srv.ctrl"
    swtpm socket --tpmstate dir="$d" --ctrl type=unixio,path="$d/sock" --tpm2 &
    pid=$!
    sleep 0.5
    scripts/run-qemu.sh "$log" 180 -machine q35 -m 512M \
        -drive if=pflash,format=raw,unit=0,readonly=on,file="$FW" "${vars[@]}" \
        -drive format=raw,file="$OUT/disk.img" \
        -chardev socket,id=chrtpm,path="$d/sock" -tpmdev emulator,id=tpm0,chardev=chrtpm -device tpm-tis,tpmdev=tpm0
    kill "$pid" 2>/dev/null; wait "$pid" 2>/dev/null; rm -rf "$d"
    local ok=0
    case "$expect" in
        boot)
            grep -aqF "SVN: loader $loader_svn, config $csvn, floor $floor ($rule)" "$log" \
                && grep -aq "OPTIMAL-CONFORMANCE: PASS" "$log" && ok=1 ;;
        refuse)
            grep -aqF "OPTIMAL-BOOT: FATAL: /boot/optimal-boot.conf: config SVN $csvn is below the floor $floor ($rule)" "$log" \
                && ! grep -aq "OPTIMAL-CONFORMANCE" "$log" && ok=1 ;;
    esac
    if [ -n "$warn" ]; then
        grep -aqF "$warn" "$log" || ok=0
    elif grep -aq "^TPM: WARNING" "$log"; then
        ok=0
    fi
    if [ $ok = 1 ]; then
        echo "svn $name: ok ($expect, floor $floor)"
    else
        echo "svn $name: WRONG (expected: $expect, floor $floor ($rule))"
        grep -a "^SVN\|FATAL\|^FAIL\|^TPM" "$log" | head -5; tail -5 "$log"
        return 1
    fi
}

# run_var <name> <config svn> <boot|refuse> <floor> <rule text> <warning
#         that must appear, or ""> <tpm|notpm> <bootstate.py floor args...>
run_var() {
    local name="$1" csvn="$2" expect="$3" floor="$4" rule="$5" warn="$6" tpm="$7"
    shift 7
    local log="$OUT/svn-$name.log" tpm_args=() pid=""
    if ! KERNEL="$OUT/conformance-svn" CMDLINE="$OB_EXPECT_CMDLINE" CONFIG_SVN="$csvn" \
        scripts/build-images.sh >"$OUT/svn-$name.build" 2>&1; then
        echo "svn $name: WRONG (image build failed)"; tail -5 "$OUT/svn-$name.build"; return 1
    fi
    local d; d=$(mktemp -d)
    python3 -I scripts/bootstate.py floor "$VARS_TEMPLATE" "$d/vars.fd" "$@" || { rm -rf "$d"; return 1; }
    if [ "$tpm" = tpm ]; then
        swtpm socket --tpmstate dir="$d" --ctrl type=unixio,path="$d/sock" --tpm2 &
        pid=$!
        sleep 0.5
        tpm_args=(-chardev socket,id=chrtpm,path="$d/sock" -tpmdev emulator,id=tpm0,chardev=chrtpm -device tpm-tis,tpmdev=tpm0)
    fi
    scripts/run-qemu.sh "$log" 180 -machine q35 -m 512M \
        -drive if=pflash,format=raw,unit=0,readonly=on,file="$FW" \
        -drive if=pflash,format=raw,unit=1,file="$d/vars.fd" \
        -drive format=raw,file="$OUT/disk.img" "${tpm_args[@]}"
    [ -n "$pid" ] && { kill "$pid" 2>/dev/null; wait "$pid" 2>/dev/null; }
    rm -rf "$d"
    local ok=0
    case "$expect" in
        boot)
            grep -aqF "SVN: loader $loader_svn, config $csvn, floor $floor ($rule)" "$log" \
                && grep -aq "OPTIMAL-CONFORMANCE: PASS" "$log" && ok=1 ;;
        refuse)
            grep -aqF "OPTIMAL-BOOT: FATAL: /boot/optimal-boot.conf: config SVN $csvn is below the floor $floor ($rule)" "$log" \
                && ! grep -aq "OPTIMAL-CONFORMANCE" "$log" && ok=1 ;;
    esac
    if [ -n "$warn" ]; then
        grep -aqF "$warn" "$log" || ok=0
    elif grep -aq "WARNING" "$log"; then
        ok=0
    fi
    if [ $ok = 1 ]; then
        echo "svn $name: ok ($expect, floor $floor)"
    else
        echo "svn $name: WRONG (expected: $expect, floor $floor ($rule))"
        grep -a "^SVN\|FATAL\|^FAIL\|WARNING" "$log" | head -5; tail -5 "$log"
        return 1
    fi
}

VAR="the floor variable"
VBAD="the newest config present (WARNING: the floor variable is damaged or was not written by Optimal Boot)"
W_VAR="Floor: WARNING: the floor variable OptimalBootFloor is damaged"
NEW="the newest config present (no anti-rollback counter or floor variable set up yet)"
CTR="the TPM anti-rollback counter"
CLR="the newest config present (WARNING: the TPM was cleared or tampered with)"
W_CLR="TPM: WARNING: the anti-rollback counter is missing"
W_SRK="TPM: WARNING: the storage root key differs"

one() {
    case "$1" in
        at-min) run at-min "" "$min" boot "$min" ;;
        below-min) run below-min "" 0 refuse "$min" ;;
        raised-at) run raised-at 5 5 boot 5 ;;
        raised-below) run raised-below 5 4 refuse 5 ;;
        raised-max) run raised-max 5 18446744073709551615 boot 18446744073709551615 ;;
        measured) run measured "" "$min" boot "$min" tpm ;;
        tpm-at) run_tpm tpm-at 7 boot 7 "$CTR" none "" counter base 7 ;;
        tpm-below) run_tpm tpm-below 6 refuse 7 "$CTR" none "" counter base 7 ;;
        tpm-esp) run_tpm tpm-esp 9 boot 7 "$CTR" none "" counter base 7 ;;
        tpm-under-base) run_tpm tpm-under-base 5 boot 5 "$CLR" none "$W_CLR" counter base -1 ;;
        tpm-unlocked) run_tpm tpm-unlocked 5 boot 5 "$CLR" none "$W_CLR" counter base 7 nolock ;;
        tpm-cleared) run_tpm tpm-cleared 5 boot 5 "$CLR" good "$W_CLR" ;;
        tpm-root-srk) run_tpm tpm-root-srk 6 refuse 7 "$CTR" wrong "$W_SRK" counter base 7 srk ;;
        var-at) run_var var-at 7 boot 7 "$VAR" "" notpm 7 ;;
        var-below) run_var var-below 6 refuse 7 "$VAR" "" notpm 7 ;;
        var-esp) run_var var-esp 9 boot 7 "$VAR" "" notpm 7 ;;
        var-runtime) run_var var-runtime 5 boot 5 "$VBAD" "$W_VAR" notpm 7 7 ;;
        var-damaged) run_var var-damaged 5 boot 5 "$VBAD" "$W_VAR" notpm 7 3 damaged ;;
        var-with-tpm) run_var var-with-tpm 5 boot 5 "$NEW" "" tpm 9 ;;
        *) echo "unknown case $1"; return 2 ;;
    esac
}

status=0
for c in $cases; do
    [ "$c" = mutants ] && continue
    one "$c" || status=1
done

if [[ " $cases " == *" mutants "* ]]; then
    B=loader/src/boot.rs
    S=core/src/svn.rs
    T=core/src/tpmnv.rs
    V=core/src/floorvar.rs
    # name # file # perl substitution # case that must fail
    MUTANTS=(
      "no-floor-check#$B#s/if !svn::admits\(floor, cfg\.svn\)/if false/#below-min"
      "floor-ignores-min#$S#s/if term > min \{/if true {/#below-min"
      "floor-off-by-one#$S#s/config_svn >= floor\.value/config_svn + 1 >= floor.value/#raised-below"
      "no-svn-event#$B#s/measured_ok &= t\.measure\(tpm::PCR_CONFIG, text\.as_bytes\(\), text\);//#measured"
      "counter-not-read#$B#s/tpmnv::authority\(true, counter, base, !srk_rec\.is_empty\(\)\)/svn::Authority::None(svn::NoAuthority::NotSetUp)/#tpm-below"
      "attributes-ignored#$T#s/&& p\.attributes & !OPTIONAL == required/\&\& true/#tpm-unlocked"
      "under-base-trusted#$S#s/if counter >= base =>/if true =>/#tpm-under-base"
      "record-lowers-floor#$B#s/tpmnv::authority\(true, counter, base, !srk_rec\.is_empty\(\)\)/if srk_rec.is_empty() { tpmnv::authority(true, counter, base, false) } else { svn::Authority::None(svn::NoAuthority::TpmCleared) }/#tpm-root-srk"
      "record-ignored#$T#s/let gone = if recorded \{/let gone = if false {/#tpm-cleared"
      "variable-not-read#$B#s/floorvar::authority\(read, !srk_rec\.is_empty\(\)\)/svn::Authority::None(svn::NoAuthority::NotSetUp)/#var-below"
      "variable-attributes-ignored#$V#s/if attrs == ATTRS =>/if true =>/#var-runtime"
      "variable-crc-ignored#$V#s/if crc32c\(&b\[\.\.16\]\) != /if false \&\& crc32c(\&b[..16]) != /#var-damaged"
      "variable-read-with-tpm#$B#s/let authority = match &tpm \{/let authority = match \&None::<Tpm> {/#var-with-tpm"
    )
    backup=$(mktemp -d)
    cp "$B" "$S" "$T" "$V" "$backup/"
    restore() { cp "$backup/boot.rs" "$B"; cp "$backup/svn.rs" "$S"; cp "$backup/tpmnv.rs" "$T"; cp "$backup/floorvar.rs" "$V"; }
    trap 'restore; rm -rf "$backup"' EXIT
    for m in "${MUTANTS[@]}"; do
        IFS='#' read -r name file sub case_name <<<"$m"
        restore
        perl -0pi -e "$sub" "$file"
        if cmp -s "$file" "$backup/$(basename "$file")"; then
            echo "mutant $name: STALE (its substitution no longer matches $file)"; status=1; continue
        fi
        if one "$case_name" >"$OUT/svn-mutant-$name.out" 2>&1; then
            echo "mutant $name: SURVIVED ($case_name still passes)"; status=1
        elif grep -aq "image build failed" "$OUT/svn-mutant-$name.out"; then
            echo "mutant $name: did not build, so it proves nothing"; status=1
        else
            echo "mutant $name: killed by $case_name"
        fi
    done
    restore
fi
exit $status
