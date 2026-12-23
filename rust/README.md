# revealctl (Rust)

Rust library with both halves of the open Reveal tool chain (Diamond 3.14, ECP5), ported
from the Python `revealctl` and `revealins`:

| module | replaces | what |
|---|---|---|
| `revealctl::analyzer` | Reveal Analyzer | JTAG over FT2232H MPSSE (libusb via `rusb`, no pyftdi/cableserver), replay of recorded Diamond sessions, trigger setup (`config`, `expr`), protocol (`protocol`), capture flow (`capture`), VCD/text export (`vcd`) |
| `revealctl::inserter` | Reveal Inserter | signal database from the synthesis output (`design`, `hdl`), probe spec (`spec`, TOML/JSON), design rules + EBR estimate (`drc`), `.rvl`/`.rvs` writer/reader (`rvl`), optional Diamond calls (`diamond`: its DRC, synthesis without the core) |

Workspace members:
- `revealctl/`: the library, plus two binaries with the same command lines as the Python tools:
  `revealctl` (info / capture / por) and `revealins` (signals / init / make / check / import / synth).
- `revealctl-py/`: PyO3 bindings, Python module `revealctl_rs`, used by `revealctl/gui.py`.

## Build
```sh
cd rust
cargo build --release          # target/release/revealctl, target/release/revealins
cargo test --release           # unit tests
./build_python.sh              # wheel target/wheels/revealctl_rs-*.whl, installed into ../.venv
```
Needs Rust >= 1.85 and libusb-1.0 (+ pkg-config/headers: Fedora `libusb1-devel`). The wheel is
abi3 (any CPython >= 3.9) and links the system libusb (no auditwheel repair).

## Python API (`import revealctl_rs`)
```python
core = revealctl_rs.load_rvl("reveal.rvl")                       # dict: depth, tus, tes, trace ...
core, settings = revealctl_rs.load_rvs("reveal.rvl", "reveal.rvs")
revealctl_rs.prepare("reveal.rvl", {"rvs": "reveal.rvs", "tu": ["TU1=0x12xx"], "te": ["TU1 THEN TU2"]})
a = revealctl_rs.Analyzer()                                       # or Analyzer(replay="trace.log")
a.check("reveal.rvl")                                             # (chip sig, rvl sig, POR status)
cap = a.capture("reveal.rvl", {"rvs": "reveal.rvs", "pos": "center"}, timeout=10,
                on_status=print, stop=lambda: False, manual=lambda: False)   # GIL released
cap.signals, cap.rows, cap.note; cap.write_vcd("out.vcd", 50.0); cap.write_txt("out.txt")

d = revealctl_rs.load_design("impl1")                             # signal tree of the synthesized design
revealctl_rs.ins_check("impl1", json.dumps(spec))                 # {"ok", "problems", "summary"}
revealctl_rs.ins_make("impl1", json.dumps(spec), "reveal.rvl")    # (rvl, rvs, problems)
revealctl_rs.ins_import("reveal.rvl"); revealctl_rs.ins_synth("proj.ldf"); revealctl_rs.diamond_drc(rvl, ldf)
```
Option names are the CLI's (`op`, `tu`, `te`, `te_off`, `and_all`, `or_all`, `final_count`,
`samples`, `triggers`, `pos`, `rvs`); spec keys are those of the TOML probe spec
(`inserter/README.md`).

## Verified (same tests as the Python tools)
- 151/151 recorded Diamond sessions replayed scan-for-scan, samples identical to Diamond's VCD.
- 40/40 hardware cases on 5 cores (ECP5-85, FT2232H), 4/4 on a revealins-built core.
- The 11 Inserter reference setups byte-for-byte (+5 rejections, +11 rules).
- `revealins` (Rust) and the Python revealins write identical files, including `Reveal_sig`.
