# revealctl

Open-source host for Lattice **Reveal** logic-analyzer cores on ECP5, replacing
Diamond's Reveal Analyzer. Talks JTAG directly through an FT2232H (pyftdi); no
Diamond, cableserver or legacy libusb needed at capture time. The `.rvl`/`.rvs` come from
Diamond's Reveal Inserter or from `revealins` (`../inserter/`). Protocol: `../docs/protocol.md`.
Grouped trace buses (nested `<Bus>`) and boolean token values in the `.rvs` are understood.

## Setup
```sh
python3 -m venv .venv && .venv/bin/pip install -r requirements.txt
```
revealctl needs only Python, pyftdi and libusb: no Diamond, no cableserver, no Lattice
drivers at capture time (Diamond is only needed to build the bitstream). Your user needs
access to the FT2232H (a udev rule with `TAG+="uaccess"` for 0403:6010); the kernel's
`ftdi_sio` driver may stay loaded, revealctl detaches it from interface A while it runs.
The cable can be unplugged and replugged at any time, also while the GUI is open; each
run reopens it. With several cables,
pick one by serial number: `--url ftdi://0x0403:0x6010:SERIAL/1`. Only one program can use the cable at a time (not together with
openFPGALoader or Diamond).

## Use
```sh
.venv/bin/python -m revealctl info    --rvl reveal.rvl
.venv/bin/python -m revealctl capture --rvl reveal.rvl --rvs reveal.rvs \
        --tu TU1=0x12xx --te "TU1 & TU3" --pos 20 --timeout 10 -o run.vcd --txt run.txt
.venv/bin/python -m revealctl por     --rvl reveal.rvl -o por.vcd
```
| Analyzer feature | revealctl |
|---|---|
| TU value / radix, `x` don't care | `--tu TU1=0x12xx` (`0x`, `0b`, `0o`, decimal; names from the .rvs work too) |
| TU operator `== != > >= < <=`, rising/falling edge | `--op TU2=">="`, `--op TU4=rise` (edge: value = bits to watch) |
| serial compare (fixed in the Inserter) | `--tu TU3=0b0100` (first bit = earliest clock) |
| TUs of any width (32-bit and more) | automatic |
| trigger expressions `& \| ^ ! ()`, `THEN`, `NEXT`, `#n`, `##n`, `(1)#n` | `--te "TU1 THEN TU2 #3"` |
| several TEs, enable/disable | `--te TE2="TU4"` (listed TEs are enabled), `--te-off TE1` |
| AND all / OR all | `--and-all` / `--or-all` |
| final event counter | `--final-count N` |
| multiple trigger capture | `--samples 16 --triggers 4` |
| trigger position pre / center / post / user | `--pos pre\|center\|post\|N` |
| manual trigger | `--manual [SECONDS]` (repeats every SECONDS until all triggers are in) |
| stop | Ctrl-C: stops the core and reads the triggers captured so far |
| timestamp, trigger signals in trace | exported as `reveal_timestamp`, `trig_<signal>`; `--timestamp-time` uses the timestamp as VCD time (sample-enable gaps) |
| POR debug | `por` reads what a POR core captured at power-up (see limitations) |
| export VCD / text | `-o file.vcd`, `--txt file.txt`; VCD has `reveal_trigger` and `reveal_segment` |
| settings from the Analyzer | `--rvs reveal.rvs` (TU ops/values, TE expressions/enables, AND all, final counter, samples/triggers) |

- If a trigger fires before its pre-trigger samples were written, only the valid samples
  are exported (as Diamond does) and a note says so.
- `-v`: log every register access. `--replay trace.log`: run offline
  against a recorded Diamond session; every JTAG scan is checked against the recording.

## Verified
The recordings and test cores are not part of this repository.
- **Replay:** 151 Diamond sessions (72 distinct setups + repeats) recorded
  over 6 cores, covering every option above:
  revealctl reproduces each one scan-for-scan, and the exported samples equal
  Diamond's own VCD export.
- **Hardware without Diamond** (ECP5-85 + FT2232H, 15 MHz TCK):
  40 cases on 5 cores: all operators, 32-bit TUs, sequences up to 8 steps, counters (incl.
  `(1)#200` landing exactly 200 samples later), `NEXT`, `##`, 3 TEs with AND/OR all, final
  counter, multiple-trigger capture (1×32 … 16×32), positions, manual trigger, serial
  compare, timestamps, trigger signals in trace, sample enable; every capture is checked
  against the test design's counter/LFSR/walking-one patterns.
- Core matrix: depths 64–1024, trace widths 16–58 bits, 1–6 TUs (original matrix).

## Limitations
- Sequence triggers on the test core occasionally (~3–5 %) fire early, with Diamond as well
  (core behaviour, docs/protocol.md §8).
- POR: implemented like Diamond, but on the test core neither Diamond nor revealctl ever
  sees the power-up capture trigger (see docs/protocol.md §8).
- Single core per design, single device on the chain (IR length 8), no SERDES debug,
  no token sets (give literal values).

## GUI
```sh
rust/build_python.sh       # once: builds the Rust library and installs revealctl_rs into .venv
.venv/bin/python -m revealctl.gui [--rvl reveal.rvl] [--rvs reveal.rvs] [--impl impl1] [--replay trace.log]
```
A Tk window running on the Rust library (`revealctl_rs`, `../rust/`), with both tools:
- **Inserter** tab: load a synthesized design (implementation dir; "Synthesize (no core)"
  runs Diamond's synthesis without the `.rvl`), filterable signal tree (red = Diamond cannot
  build it, grey = RTL-only), core options, trace list (order, slices via edit, groups),
  trigger units and expressions, Check (design rules + EBR estimate, optionally Diamond's own
  DRC), Generate `.rvl/.rvs`, Open/Save spec (TOML/JSON), Import `.rvl`, and
  **Open in analyzer**, which loads the generated files into the tabs below.
- **LA Trigger** tab (TU operator/value, TE enable/expression, OR/AND all, samples per trigger,
  number of triggers, final event counter, position) and **LA Waveform** tab (mouse wheel
  scrolls, Ctrl+wheel or −/+ zooms, click places a cursor; red = trigger, dashed blue =
  segment boundary). Toolbar: Run, Manual trigger, Stop, Check core, Export VCD / text.
`--replay` runs the analyzer offline against a recorded Diamond session. The previous
pure-Python GUI is still there as `python -m revealctl.gui_py`.

## Installing on another PC
`tools/make_dist.sh` builds `dist/revealctl-<version>.tar.gz` (≈ 5 MB): package, bundled
Python wheels incl. `revealctl_rs` (offline install), the Rust CLIs (`revealctl-rs`,
`revealins`) and Rust source, `install.sh`, udev rule, `INSTALL.md`, and `revealctl-selftest`
which checks the installation without hardware.
