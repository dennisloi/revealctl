#!/usr/bin/env bash
# revealrva-fixed.sh - launch Reveal Analyzer with both workarounds applied:
#   TOOLRTF      -> cableserver can find its install dir (otherwise exits at startup)
#   ./lib first  -> legacy libusb-0.1 instead of Fedora's libusb-compat (otherwise deadlock)
HERE=$(cd "$(dirname "$0")" && pwd)
DIAMOND=${DIAMOND:-/opt/lscc/diamond/3.14}

if [ ! -e "$HERE/lib/libusb-0.1.so.4" ]; then
    echo "missing $HERE/lib/libusb-0.1.so.4 - run ./build_libusb_legacy.sh first" >&2
    exit 1
fi

# a stale, deadlocked cableserver would be reused by Reveal - remove it
pkill -x cableservermain 2>/dev/null && echo "killed stale cableservermain"

export TOOLRTF=$DIAMOND
export LD_LIBRARY_PATH="$HERE/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
exec "$DIAMOND/bin/lin64/revealrva" "$@"
