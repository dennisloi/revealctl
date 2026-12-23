# revealins

Creates Lattice **Reveal Inserter** projects (`.rvl` + `.rvs`) from Diamond's synthesis
output, without the Inserter GUI. The files are the ones the Inserter itself writes (same
elements, attributes and defaults), so Diamond's istflow builds them, the Diamond Inserter
and Analyzer open them, and `revealctl` captures with them. Separate from revealctl; pure
Python ≥ 3.9 standard library (TOML specs need 3.11, or `pip install tomli`, or use JSON).
Findings and file formats: `../docs/inserter.md`. A Rust port with the same command line
(`rust/target/release/revealins`) and the GUI's Inserter tab are in `../rust/`.

```
synthesized design  ──revealins──▶  reveal.rvl + reveal.rvs  ──Diamond (istflow)──▶  bitstream with core
 impl1/*.lsedata                    probe.toml: what to trace / trigger                 ──revealctl──▶ VCD
```

## Workflow
```sh
pip install ./inserter            # or: PYTHONPATH=inserter python3 -m revealins ...

# 1. synthesize WITHOUT a Reveal core (Diamond: Synthesize Design, or):
revealins synth myproj.ldf        # excludes the project's .rvl for this run, .ldf left unchanged
# 2. see what can be probed
revealins signals impl1 'u_ctrl/*'
# 3. describe the probe (start from a generated template listing every signal)
revealins init impl1 -o probe.toml
# 4. check + write reveal.rvl / reveal.rvs (next to probe.toml, or -o)
revealins make probe.toml [--diamond]       # --diamond: also run Diamond's own DRC on the files
# 5. build: add the .rvl to the project once (Tcl: prj_src add reveal.rvl), run the flow
```
`revealins import reveal.rvl -o probe.toml` converts an existing (GUI-made) project into a
spec.

## Spec (`probe.toml`)
```toml
netlist = "impl1"                 # implementation dir after synthesis (relative to this file)

[core]
name = "top_LA0"                  # default <top>_LA0
clock = "clk"
depth = 1024                      # 16 .. 65536
memory = "EBR"                    # trace buffer: EBR | DRAM
timestamp = 0                     # timestamp bits (0 = off, true = minimum)
include_trigger = false           # also store the trigger signals
capture = "single"                # single | multiple
min_samples = 8                   # multiple: minimum samples per trigger
sample_enable = "!valid_n"        # '!' = active low
final_counter = 0                 # final event counter maximum, 0 = off
radix = "hex"                     # default TU radix for values without prefix
trigger_out = { net = "trig_o", type = "IO", active_low = false, min_pulse = 0 }
por = { enable = "por_arm", active_low = false, triggers = 1 }
trace = [
    "cnt",                        # whole signal
    "u_core/state_q",             # hierarchy with '/'
    "u_dma/addr[15:8]",           # slice, in the declared direction ([0:7] for 'to' ranges)
    { bus = "hs", signals = ["valid", "ready"] },   # named group
]

[[tu]]                            # trigger units, TU1, TU2, ... in order
name = "START"                    # optional
signals = ["u_core/state_q"]
op = "=="                         # == != > >= < <= rise fall serial
value = "0x1x"                    # 0x.. 0b.. 0o.. 0d.., TOML integer = decimal; x = don't care

[[te]]                            # trigger expressions
expr = "START THEN TU2 #4"        # & | ^ ! () THEN NEXT #n ##n (1)
max_sequence = 2                  # optional: derived from the expression
max_count = 4                     # optional: derived
memory = "EBR"                    # EBR | slice
enabled = true                    # Analyzer default
```
Names follow the Inserter. VHDL names are case-insensitive (stored lowercased), Verilog
names keep their case. Signals that synthesis merged into another net (port connections)
are still available (`rtl-only` in `signals`), because istflow inserts the core at RTL.

## What `make` checks
All of the Inserter's design rules (docs/inserter.md §6), the EBR count (the same number
Diamond's DRC prints), and what Diamond cannot debug: signals inside generate blocks,
2-D arrays and records (the Inserter does not list them). Integer and enumeration
signals are fine (buses with a token set). Unknown names come with suggestions.

## Verification
- Offline: output for 11 setups is identical to what Diamond 3.14's Inserter wrote
  (recorded), 5 rule violations are rejected like Diamond, and 12 more rule checks pass.
- Against a live Diamond: Inserter Tcl vs revealins, Diamond's DRC and its round trip on
  revealins' files.
- Hardware: a revealins-only core (ECP5-85, revealctl), every signal checked sample by sample.

The test files come from Diamond and are not part of this repository.

## Limitations
- One core per design; LSE synthesis (`.lsedata`); tested on ECP5 (the device family comes
  from the `.synproj`, EBR limits are known for ECP5 only).
- 2-D arrays, records and signals inside generate blocks cannot be probed.
- Inserting the core is still done by Diamond's istflow during synthesis.
