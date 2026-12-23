#!/usr/bin/env bash
# make_dist.sh - build dist/revealctl-<version>.tar.gz, a self-contained bundle to install
# revealctl on another Linux PC (works offline: Python dependencies are included as wheels).
set -euo pipefail
cd "$(dirname "$0")/.."
VER=$(sed -n 's/^version = "\(.*\)"/\1/p' pyproject.toml)
NAME=revealctl-$VER
OUT=dist/$NAME
rm -rf "$OUT" "dist/$NAME.tar.gz"
mkdir -p "$OUT/wheels" "$OUT/docs" "$OUT/bin"

# Rust library: binaries, the Python module wheel (the GUI uses it), and its source
rust/build_python.sh
cp rust/target/release/revealctl "$OUT/bin/revealctl-rs"
cp rust/target/release/revealins "$OUT/bin/revealins"
cp rust/target/wheels/revealctl_rs-*.whl "$OUT/wheels/"
rsync -a --exclude target rust "$OUT/"

# package source (no caches)
cp pyproject.toml LICENSE "$OUT/"
rsync -a --exclude __pycache__ revealctl "$OUT/"
cp docs/protocol.md docs/inserter.md "$OUT/docs/"

# python dependencies, pure-python wheels -> offline install anywhere
cat > "$OUT/requirements.txt" <<'EOF'
# Python packages needed by revealctl (Python >= 3.9). Installed by install.sh from ./wheels.
pyftdi>=0.57      # FTDI MPSSE access (JTAG)
pyusb>=1.2        # USB access, used by pyftdi (needs the system libusb-1.0)
pyserial>=3.5     # used by pyftdi
EOF
.venv/bin/pip download -q -d "$OUT/wheels" --only-binary=:all: -r "$OUT/requirements.txt"
.venv/bin/pip wheel -q --no-deps -w "$OUT/wheels" .

cat > "$OUT/60-revealctl-ftdi.rules" <<'EOF'
# revealctl: give the logged-in user access to FT2232H JTAG cables (0403:6010).
# The ftdi_sio serial driver may stay loaded; revealctl detaches it while running.
SUBSYSTEM=="usb", ATTRS{idVendor}=="0403", ATTRS{idProduct}=="6010", MODE="0660", TAG+="uaccess"
EOF

cat > "$OUT/install.sh" <<'EOF'
#!/usr/bin/env bash
# install.sh [DIR] - install revealctl into a Python virtualenv (default ~/.local/share/revealctl)
# and link the commands into ~/.local/bin. Offline: uses the bundled wheels.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
DEST=${1:-$HOME/.local/share/revealctl}
PY=${PYTHON:-python3}

say() { printf '\n== %s\n' "$*"; }
need_sys=()

say "Python"
$PY -c 'import sys; assert sys.version_info >= (3, 9), sys.version' 2>/dev/null \
  || { echo "need Python >= 3.9 (found: $($PY --version 2>&1))"; exit 1; }
$PY --version
$PY -c 'import venv, ensurepip' 2>/dev/null || need_sys+=("python3 venv/ensurepip (Debian/Ubuntu: python3-venv)")
$PY -c 'import tkinter' 2>/dev/null || need_sys+=("Tkinter for the GUI (Fedora: python3-tkinter, Debian/Ubuntu: python3-tk, Arch: tk)")
$PY -c 'import ctypes.util, sys; sys.exit(not ctypes.util.find_library("usb-1.0"))' || need_sys+=("libusb-1.0 (Fedora: libusb1, Debian/Ubuntu: libusb-1.0-0, Arch: libusb)")
if [ ${#need_sys[@]} -gt 0 ]; then
  echo "missing system packages:"; printf '  - %s\n' "${need_sys[@]}"
  if printf '%s\n' "${need_sys[@]}" | grep -q venv; then exit 1; fi
  echo "(continuing; install them later)"
fi

say "virtualenv in $DEST"
$PY -m venv "$DEST"
"$DEST/bin/pip" install -q --no-index --find-links "$HERE/wheels" revealctl revealctl_rs
mkdir -p "$HOME/.local/bin" "$DEST/rbin"
for c in revealctl revealctl-gui revealctl-selftest; do ln -sf "$DEST/bin/$c" "$HOME/.local/bin/$c"; done
for c in revealctl-rs revealins; do cp "$HERE/bin/$c" "$DEST/rbin/$c"; ln -sf "$DEST/rbin/$c" "$HOME/.local/bin/$c"; done
echo "commands linked in ~/.local/bin: revealctl, revealctl-gui, revealctl-selftest, revealctl-rs, revealins"
"$HOME/.local/bin/revealins" --version >/dev/null 2>&1 || echo "NOTE: the prebuilt Rust binaries do not run here; rebuild with: (cd $HERE/rust && cargo build --release)"
case ":$PATH:" in *":$HOME/.local/bin:"*) ;; *) echo "NOTE: add ~/.local/bin to your PATH";; esac

say "USB access (udev rule)"
if [ -e /etc/udev/rules.d/60-revealctl-ftdi.rules ]; then
  echo "already installed"
elif [ "${NO_UDEV:-}" = 1 ]; then
  echo "skipped (NO_UDEV=1). To install later:"
  echo "  sudo cp $HERE/60-revealctl-ftdi.rules /etc/udev/rules.d/ && sudo udevadm control --reload && sudo udevadm trigger"
else
  echo "installing /etc/udev/rules.d/60-revealctl-ftdi.rules (needs sudo; NO_UDEV=1 to skip)"
  sudo cp "$HERE/60-revealctl-ftdi.rules" /etc/udev/rules.d/ \
    && sudo udevadm control --reload && sudo udevadm trigger \
    && echo "done - re-plug the JTAG cable"
fi

say "self test (no hardware needed)"
"$DEST/bin/revealctl-selftest" || true
EOF
chmod +x "$OUT/install.sh"

cat > "$OUT/INSTALL.md" <<'EOF'
# revealctl — installation

Open-source replacement for Lattice Diamond's Reveal Analyzer and Reveal Inserter (ECP5 +
FT2232H JTAG cable). Needs nothing from Diamond at capture time; Diamond is only used to
synthesize and build the bitstream. The `.rvl`/`.rvs` files come from `revealins` (or the GUI's
Inserter tab) or from Diamond's Inserter.

Contents: `revealctl` (Python CLI), `revealctl-gui` (Tk GUI on the Rust library),
`revealctl-rs` / `revealins` (Rust CLIs), the Rust library + Python module (`rust/`,
prebuilt wheel `wheels/revealctl_rs-*.whl`, Linux x86_64, any Python >= 3.9).

## Requirements
System (install with your package manager):

| what | Fedora | Debian / Ubuntu | Arch |
|---|---|---|---|
| Python ≥ 3.9 with venv | `python3` | `python3 python3-venv` | `python` |
| libusb 1.0 | `libusb1` | `libusb-1.0-0` | `libusb` |
| Tkinter (GUI only) | `python3-tkinter` | `python3-tk` | `tk` |

Python packages (`requirements.txt`, bundled as wheels in `wheels/`, installed automatically):
`pyftdi >= 0.57`, `pyusb >= 1.2`, `pyserial >= 3.5`, plus `revealctl_rs` (the Rust library).

Only to rebuild the Rust parts (other CPU, older glibc): Rust/cargo ≥ 1.85 and libusb
development files (Fedora `libusb1-devel`, Debian `libusb-1.0-0-dev`), then `rust/build_python.sh`.

## Install
```sh
tar xzf revealctl-1.1.0.tar.gz && cd revealctl-1.1.0
./install.sh                 # venv in ~/.local/share/revealctl, commands in ~/.local/bin
                             # asks for sudo once to install the udev rule (NO_UDEV=1 skips)
```
Manual alternative: `python3 -m venv venv && venv/bin/pip install --no-index --find-links wheels revealctl`
(or with internet: `pip install -r requirements.txt` and run from this folder with `python3 -m revealctl`).

## Check
```sh
revealctl-selftest           # checks the Rust module, libusb, cable and Tk
revealctl info --rvl path/to/reveal.rvl
revealctl-gui --rvl path/to/reveal.rvl --rvs path/to/reveal.rvs [--impl path/to/impl1]
revealins signals path/to/impl1          # probe-able signals of a synthesized design
revealins make probe.toml                # .rvl/.rvs from a probe spec (inserter/README.md)
```

## Notes
- The cable must not be in use by another program (Diamond, openFPGALoader) at the same time.
- The `ftdi_sio` kernel driver can stay loaded.
- The `.rvl`/`.rvs` must belong to the bitstream on the FPGA (signature check; `--force` skips it).
- Usage and options: `revealctl/README.md`; protocol: `docs/protocol.md`.
EOF

tar -C dist -czf "dist/$NAME.tar.gz" "$NAME"
echo "dist/$NAME.tar.gz ($(du -h "dist/$NAME.tar.gz" | cut -f1))"
