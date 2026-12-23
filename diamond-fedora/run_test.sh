#!/usr/bin/env bash
# run_test.sh - run the Reveal USB-detect hang reproducer in several configurations.
#
#   ./run_test.sh            run all scenarios
#   ./run_test.sh baseline   Diamond env + system libusb-0.1 (expected: HANG on Fedora)
#   ./run_test.sh control    same, but WITHOUT libsftcjtag loaded (expected: OK)
#   ./run_test.sh fixed      Diamond env + ./lib legacy libusb-0.1 (expected: OK)
#
# Env: DIAMOND (default /opt/lscc/diamond/3.14), TIMEOUT (default 5)
set -u
cd "$(dirname "$0")"
HERE=$PWD
DIAMOND=${DIAMOND:-/opt/lscc/diamond/3.14}
TIMEOUT=${TIMEOUT:-5}
FIXDIR=$HERE/lib

make -s repro || exit 1

# Same LD_LIBRARY_PATH construction as $DIAMOND/bin/lin64/diamond_env:
#   ${bindir}:${fpgabindir}:${LD_LIBRARY_PATH}
diamond_ldpath() {
    local extra=${1:-}
    local p="$DIAMOND/bin/lin64:$DIAMOND/ispfpga/bin/lin64"
    [ -n "$extra" ] && p="$p:$extra"
    echo "$p"
}

run() {
    local name=$1 ldpath=$2; shift 2
    echo "=================================================================="
    echo "Scenario: $name"
    echo "LD_LIBRARY_PATH=$ldpath"
    echo "------------------------------------------------------------------"
    LD_LIBRARY_PATH=$ldpath TOOLRTF=$DIAMOND FOUNDRY=$DIAMOND/ispfpga \
        REPRO_HOLD=1 ./repro --timeout="$TIMEOUT" "$@" &
    local pid=$!
    # if it hangs, grab a stack trace while the watchdog holds it
    ( sleep "$((TIMEOUT + 1))"
      if kill -0 "$pid" 2>/dev/null && command -v eu-stack >/dev/null; then
          echo "--- stack of hung process (thread in libusb) ---"
          eu-stack -p "$pid" 2>/dev/null | grep -E 'TID|libusb|usb_init|lll_lock|mutex' | head -20
          kill -9 "$pid" 2>/dev/null
      fi ) &
    local helper=$!
    wait "$pid"; local rc=$?
    kill "$helper" 2>/dev/null; wait "$helper" 2>/dev/null
    [ $rc -eq 137 ] && rc=2
    RESULTS+=("$(printf '%-9s rc=%d  %s' "$name" "$rc" \
        "$([ $rc -eq 0 ] && echo OK || { [ $rc -eq 2 ] && echo HANG || echo ERROR; })")")
    echo
}

RESULTS=()
want=${1:-all}

[[ $want == all || $want == baseline ]] && run baseline "$(diamond_ldpath)"
[[ $want == all || $want == control  ]] && run control  "$(diamond_ldpath)" --no-sftcjtag
if [[ $want == all || $want == fixed ]]; then
    if [ -e "$FIXDIR/libusb-0.1.so.4" ]; then
        run fixed "$(diamond_ldpath "$FIXDIR")"
    else
        echo "Scenario: fixed  -> SKIPPED ($FIXDIR/libusb-0.1.so.4 missing; run ./build_libusb_legacy.sh)"
        RESULTS+=("fixed     skipped")
    fi
fi

echo "======================== SUMMARY ========================"
printf '%s\n' "${RESULTS[@]}"
