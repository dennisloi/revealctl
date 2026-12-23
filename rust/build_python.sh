#!/usr/bin/env bash
# build_python.sh [PYTHON] - build the Rust library, its CLI binaries and the Python module
# revealctl_rs (wheel in rust/target/wheels), and install the wheel into PYTHON's environment
# (default: the project .venv). Needs cargo (Rust >= 1.85) and libusb-1.0 headers/pkg-config.
set -euo pipefail
cd "$(dirname "$0")"
PY=${1:-../.venv/bin/python}
cargo build --release
"$PY" -m pip install -q "maturin>=1.5,<2"
rm -f target/wheels/revealctl_rs-*.whl
"$PY" -m maturin build --release --auditwheel skip -m revealctl-py/Cargo.toml -o target/wheels
"$PY" -m pip install -q --force-reinstall target/wheels/revealctl_rs-*.whl
echo "built: target/release/revealctl target/release/revealins target/wheels/$(cd target/wheels && ls revealctl_rs-*.whl)"
"$PY" -c "import revealctl_rs; print('revealctl_rs', revealctl_rs.__version__, 'installed')"
