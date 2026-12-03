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
# Then the mutants: one-line breaks of the floor code that a case must
# catch. The files are restored whatever happens.
set -uo pipefail
cd "$(dirname "$0")/.."
OUT=$(mkdir -p ../build/ob && cd ../build/ob && pwd)
FW=${OVMF_CODE:-/usr/share/OVMF/OVMF_CODE_4M.fd}
ALL="at-min below-min raised-at raised-below raised-max measured"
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

one() {
    case "$1" in
        at-min) run at-min "" "$min" boot "$min" ;;
        below-min) run below-min "" 0 refuse "$min" ;;
        raised-at) run raised-at 5 5 boot 5 ;;
        raised-below) run raised-below 5 4 refuse 5 ;;
        raised-max) run raised-max 5 18446744073709551615 boot 18446744073709551615 ;;
        measured) run measured "" "$min" boot "$min" tpm ;;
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
    # name # file # perl substitution # case that must fail
    MUTANTS=(
      "no-floor-check#$B#s/if !svn::admits\(floor, cfg\.svn\)/if false/#below-min"
      "floor-ignores-min#$S#s/if term > min \{/if true {/#below-min"
      "floor-off-by-one#$S#s/config_svn >= floor\.value/config_svn + 1 >= floor.value/#raised-below"
      "no-svn-event#$B#s/measured_ok &= t\.measure\(tpm::PCR_CONFIG, text\.as_bytes\(\), text\);//#measured"
    )
    backup=$(mktemp -d)
    cp "$B" "$S" "$backup/"
    restore() { cp "$backup/boot.rs" "$B"; cp "$backup/svn.rs" "$S"; }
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
