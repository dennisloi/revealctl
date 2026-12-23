# revealctl: open-source Lattice Reveal (Analyzer + Inserter) for ECP5

Open replacement for the two halves of Lattice Diamond's **Reveal** on-chip logic analyzer,
written from recorded Diamond sessions, its Tcl interface and the files it writes:

- **Analyzer** (Reveal Analyzer): talks to a Reveal core over JTAG with an FT2232H cable
  (libusb only: no Diamond, no cableserver, no Lattice drivers at capture time). Trigger
  setup (all operators, sequences, counters, several TEs, AND/OR all, final event counter),
  multiple-trigger capture, trigger position, manual trigger, stop, POR read-out,
  timestamps, VCD/text export.
- **Inserter** (Reveal Inserter): builds the `.rvl`/`.rvs` project files from Diamond's
  synthesis output (`impl1/*.lsedata`), with the Inserter's design rules and resource
  estimate. Diamond's istflow still inserts the core during synthesis.

Both exist twice:

| | Python | Rust |
|---|---|---|
| Analyzer | `revealctl/` (`python -m revealctl`) | `rust/revealctl` crate, module `analyzer`, binary `revealctl` |
| Inserter | `inserter/revealins/` (`python -m revealins`) | same crate, module `inserter`, binary `revealins` |
| GUI | `revealctl/gui_py.py` (analyzer only) | `revealctl/gui.py`: Tk GUI with analyzer **and** inserter, on the Rust library through the Python module `revealctl_rs` (`rust/revealctl-py`) |

The two implementations have the same command lines and the same output. Both were checked
against Diamond and on hardware with a test suite that is not in this repository (see
"Testing").

Target: Lattice Diamond 3.14, ECP5 (tested on LFE5UM5G-85F, ECP5-5G evaluation board),
FT2232H cable (interface A, 0403:6010), Linux.

## Repository layout
| path | what |
|---|---|
| `revealctl/` | Python Analyzer: CLI, GUIs, installation self test |
| `inserter/` | Python Inserter (`revealins`) and its README (spec reference) |
| `rust/` | Rust workspace: library + CLIs (`revealctl/`), Python bindings (`revealctl-py/`), `build_python.sh` |
| `docs/` | `protocol.md` (JTAG protocol and register map), `inserter.md` (.rvl/.rvs formats, naming, design rules, EBR formula, quirks) |
| `diamond-fedora/` | workaround for Diamond's Reveal "Detect USB" hang on Fedora (legacy libusb-0.1) |
| `tools/make_dist.sh` | builds a portable install bundle (`dist/revealctl-<version>.tar.gz`) |

## Requirements
- Linux, Python ≥ 3.9 with venv, Tkinter for the GUI, libusb-1.0
  (Fedora `python3-tkinter libusb1`, Debian/Ubuntu `python3-venv python3-tk libusb-1.0-0`).
- Rust ≥ 1.85 (cargo) and libusb headers (Fedora `libusb1-devel`, Debian `libusb-1.0-0-dev`)
  for the Rust parts and the GUI.
- Access to the cable for your user: udev rule
  `SUBSYSTEM=="usb", ATTRS{idVendor}=="0403", ATTRS{idProduct}=="6010", MODE="0660", TAG+="uaccess"`
  (e.g. `/etc/udev/rules.d/60-revealctl-ftdi.rules`, then `sudo udevadm control --reload && sudo udevadm trigger`).
  The kernel's `ftdi_sio` may stay loaded; both implementations detach it while they run.
- Lattice Diamond 3.14 only to synthesize and build bitstreams (and for the optional
  cross-checks against Diamond).

## Setup
```sh
python3 -m venv .venv
.venv/bin/pip install -r requirements.txt     # pyftdi, pyusb, pyserial (Python analyzer)
rust/build_python.sh                          # Rust library, CLIs, and revealctl_rs into .venv
.venv/bin/python -m revealctl.selftest        # checks the installation, no hardware needed
```
Rust binaries: `rust/target/release/revealctl`, `rust/target/release/revealins`.

## Run the GUI
```sh
.venv/bin/python -m revealctl.gui [--impl path/to/impl1] [--rvl reveal.rvl --rvs reveal.rvs]
# offline, replaying a recorded session:
.venv/bin/python -m revealctl.gui --rvl reveal.rvl --rvs reveal.rvs --replay trace.log
```
- **Inserter** tab: load a synthesized design (or *Synthesize (no core)…* with Diamond), pick
  signals in the tree (→ Trace, → new TU, clock, sample enable), set the core options, edit
  trigger units/expressions (*Triggers* sub-tab), **Check**, **Generate .rvl/.rvs…**,
  **Open in analyzer**. Specs can be saved/loaded (TOML/JSON); existing `.rvl` files imported.
- **LA Trigger** tab: TU operators/values, TE expressions/enables, OR/AND all, samples per
  trigger, number of triggers, final counter, position; toolbar **Run**, **Manual trigger**,
  **Stop**, **Check core**, **Export VCD/text**.
- **LA Waveform** tab: wheel scrolls, Ctrl+wheel or −/+ zooms, click sets the cursor
  (values next to the names); red = trigger, dashed blue = segment boundary.

## From your design to a capture
```sh
# 1. synthesize without a Reveal core (or Diamond GUI: Synthesize Design)
rust/target/release/revealins synth myproj.ldf
# 2. describe the probe
rust/target/release/revealins signals impl1 'u_ctrl/*'
rust/target/release/revealins init impl1 -o probe.toml      # template listing every signal; edit it
rust/target/release/revealins make probe.toml               # reveal.rvl + reveal.rvs (--diamond: Diamond's DRC too)
# 3. add reveal.rvl to the Diamond project once (Tcl: prj_src add reveal.rvl), build, flash
# 4. capture
rust/target/release/revealctl info    --rvl reveal.rvl
rust/target/release/revealctl capture --rvl reveal.rvl --rvs reveal.rvs \
        --tu TU1=0x12xx --te "TU1 THEN TU2 #3" --pos center --timeout 10 -o run.vcd
```
The Python tools take the same arguments: `python -m revealctl ...`, `PYTHONPATH=inserter
python -m revealins ...`. Option reference: `revealctl/README.md`, spec reference:
`inserter/README.md`, Rust API: `rust/README.md`.

## Testing
The checks in this repository are basic. They show that the tool installs and builds, not
that captures are correct:
```sh
.venv/bin/python -m revealctl.selftest      # Rust module loads; libusb, cable (optional) and Tk found
(cd rust && cargo test --release)           # a few unit tests: trigger expressions, HDL reader, cable URL
```
GitHub Actions runs the same checks, installs the Python packages and builds the Rust programs.

Nothing here tests the JTAG protocol, sample decoding, VCD export or the generated
`.rvl`/`.rvs` files. Those are covered by a separate, private regression suite. It is not
published because it consists largely of files produced by Lattice's tools. It contains:
- 151 recorded Diamond Analyzer sessions, replayed scan by scan, with the samples compared
  to Diamond's own VCD export;
- 11 setups compared with the files Diamond's Inserter writes;
- 40 capture cases on an ECP5 board, plus captures from a core built with `revealins`.

To check a change yourself, with Diamond installed:
- **Analyzer:** capture the same signals with revealctl and with Diamond's Analyzer, and compare
  the VCD exports.
- **Inserter:** `revealins make probe.toml --diamond` also runs Diamond's own design rule check
  on the generated files.

## Portable install
`tools/make_dist.sh` builds `dist/revealctl-<version>.tar.gz` (Python packages + wheels for
offline install, `revealctl_rs` wheel, Rust binaries and source, udev rule, `install.sh`,
`INSTALL.md`). On the other PC: `tar xzf …; cd revealctl-…; ./install.sh; revealctl-selftest`.

## Documentation
- `docs/protocol.md`: JTAG layer, register map, trigger tables, session sequences, trace data.
- `docs/inserter.md`: how Diamond's Inserter/istflow work, `.rvl`/`.rvs` formats, naming
  rules, design rules, EBR estimate, what istflow accepts (slices, booleans,
  integers, enumerations) and refuses, quirks.
- `revealctl/README.md`, `inserter/README.md`, `rust/README.md`: usage of each part.
- `diamond-fedora/README.md`: Fedora fix.

## Limitations
- One core per design, one device on the JTAG chain (IR length 8), ECP5, LSE synthesis.
- POR cores: implemented like Diamond, but the test core never triggers at power-up, with
  Diamond either (docs/protocol.md §8). Sequence triggers on the test core fire early in
  ~3–5 % of runs, also with Diamond (core behaviour).
- 2-D arrays, records and signals inside generate blocks cannot be probed.
- No SERDES debug, no Wishbone master.

## License
MIT, see `LICENSE`. This repository contains no Lattice documents, binaries, core files,
bitstreams or tool output.

Lattice, Diamond, Reveal and ECP5 are trademarks of Lattice Semiconductor Corporation. This
project is independent and not affiliated with or endorsed by Lattice.
