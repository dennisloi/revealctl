#!/usr/bin/env bash
# build_libusb_legacy.sh - build the original standalone libusb 0.1.12
# (no libusb-1.0 dependency) into ./lib, for use by Diamond only.
set -euo pipefail
cd "$(dirname "$0")"
HERE=$PWD
VER=0.1.12
TARBALL=libusb-$VER.tar.gz
URL="https://downloads.sourceforge.net/project/libusb/libusb-0.1%20%28LEGACY%29/$VER/$TARBALL"
# Optional: pin the tarball hash (SHA256=... ./build_libusb_legacy.sh)
SHA256=${SHA256:-37f6f7d9de74196eb5fc0bbe0aea9b5c939de7f500acba3af6fd643f3b538b44}

mkdir -p build lib
cd build
if [ ! -f "$TARBALL" ]; then
    echo "Downloading $URL"
    curl -fL --retry 3 -o "$TARBALL" "$URL"
fi
echo "sha256: $(sha256sum "$TARBALL")"
[ -n "$SHA256" ] && echo "$SHA256  $TARBALL" | sha256sum -c -

rm -rf "libusb-$VER"
tar xzf "$TARBALL"
cd "libusb-$VER"

# Old autoconf scripts guess an ancient host; force it. Build C library only
# (the C++ libusbpp and docs don't build cleanly with modern toolchains).
./configure --build=x86_64-pc-linux-gnu --prefix="$HERE/build/install" \
            --disable-build-docs --disable-static \
            CFLAGS="-O2 -g -std=gnu89 -Wno-error" >../configure.log 2>&1 \
    || { echo "configure failed, see build/configure.log"; exit 1; }
make libusb.la >../make.log 2>&1 \
    || { echo "make failed, see build/make.log"; tail -30 ../make.log; exit 1; }

cp -av .libs/libusb-0.1.so.4* "$HERE/lib/"
echo
echo "Built: $(ls "$HERE"/lib/libusb-0.1.so.4*)"
echo "Dependencies (must NOT contain libusb-1.0):"
ldd "$HERE/lib/libusb-0.1.so.4"
