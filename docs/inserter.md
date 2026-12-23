# Reveal Inserter: project files, naming and rules (Diamond 3.14, ECP5)

Reference for `revealins` (`inserter/`), the open replacement for the Reveal Inserter GUI.
Sources of every statement below:

- the Inserter's own Tcl interface (`rvl_project`, `rvl_trace`, `rvl_tu`, `rvl_te` in
  `diamondc`, after `prj_project open`; help in `data/extend_tcl/help/rvl_help.txt`),
  driven by scripts;
- its message catalogue `ispfpga/msgdata/inserter.xml` (all DRC texts);
- `rvl_project run -drc` probing (limits, the EBR sweep), istflow builds of hand-written
  files, and hardware captures with revealctl.

## 1. How the Diamond flow works

1. **Reveal Inserter** is only an editor for two XML files, `.rvl` and `.rvs`. It gets its
   design tree from **its own RTL elaboration** (Verific: "design load finished"), not from
   the synthesized netlist.
2. **istflow** runs inside *Synthesize Design* when a `.rvl` is a project source. It
   elaborates the RTL again, checks the `.rvl` (the same DRC), and generates the core
   (`impl1/reveal_workspace/`). It rewrites every module on the path to a probed signal
   (uniquified copies in `tmpreveal/`, deleted afterwards), adds `rvl_alias` to the `.lpf`,
   and then LSE synthesizes the result.
3. The core is therefore inserted **at RTL**. A signal that synthesis would optimise away or
   merge is kept, because the probe now uses it.

## 2. Using the synthesized output as the signal source

`impl1/<title>_impl1.lsedata` (written by LSE in every *Synthesize Design*) is a flattened
RTL-level netlist. It lists every net under its hierarchical RTL name (`u_cnt/c[3]`), the
registers, the top ports and the clock nets. Its names are the Inserter's names, with these
exceptions. revealins handles all of them; the HDL sources come from the `.synproj` next to
the `.lsedata`.

| Case | netlist (`.lsedata`) | Inserter | revealins |
|---|---|---|---|
| VHDL identifiers | source case (`MixedCase`) | **lowercased** (`mixedcase`); `MixedCase` = "does not exist" | lowercases every part of a name that lies in a VHDL scope; Verilog keeps its case (`u_vlog/MixAsc`) |
| port connections | one net survives (`u_lfsr/r`); `lfsr_a`, `u_lfsr/q`, `u_cnt/en` are gone | all names exist | adds the declared RTL signals that are missing (listed as `rtl-only`) |
| range direction | indices only | `asc8[0:7]` for `(0 to 7)`; `[7:0]` = "does not exist" | direction from the HDL declaration |
| integer / enum / boolean | plain bit vectors | typed (token sets, see §5) | types from the HDL |
| signals inside a generate block | `u_cnt/g_tgl[0].t` | unreachable (9 spellings tried) | listed as unsupported |
| 2-D arrays | `arr[0][2]` | not in the tree (also UG "Limitations") | unsupported |
| generics | none | not signals | evaluated for widths (`W - 1 downto 0`) |

The instance → module mapping comes from `<top>_prim.v`, where LSE names a module by its
generics (`ins_cnt(12)`). The `.synproj` gives the device family, the top and the HDL files
with their languages.

**The netlist must come from a synthesis without a core.** With a `.rvl` in the project,
istflow's rewritten hierarchy is what LSE sees: the probed nets get the core's names and
most hierarchical signals disappear from the netlist (13 instead of 32 signals on the test
design). `revealins synth project.ldf` excludes the `.rvl` for one *Synthesize Design* and
leaves the `.ldf` byte-identical.

## 3. `.rvl` (Inserter project)

```xml
<Project ModBy="Inserter" SigType="0" Name="/abs/path/reveal.rvl" Date="2026-11-19">
    <IP Version="1_6_042617"/>
    <Design DesignEntry="Schematic/Mixed HDL" Synthesis="lse" DeviceFamily="ECP5UM5G" DesignName="ins"/>
    <Core InsertDataset="0" Insert="1" Reveal_sig="608354306" Name="ins_top_LA0" ID="0">
        <Setting>
            <Clock SampleClk="clk" SampleEnable="1" EnableClk="pulse" EnableClk_Pri="1"/>
            <TraceBuffer Implementation="1" BitTimeStamp="20" hasTimeStamp="1" IncTrigSig="1" BufferDepth="512"/>
            <Capture Mode="1" MinSamplesPerTrig="32"/>
            <POR TriggerEnable="1" EnableSignal="pulse" EnablePolarity="0" NumberOfTrigger="4"/>   (only with POR)
            <Event CntEnable="1" MaxEventCnt="64"/>
            <TrigOut Polarity="1" MinPulseWidth="5" TrigOutNetType="2" EnableTrigOut="1" TrigOutNet="my_trig"/>
            <DistRAM Disable="0"/>
        </Setting>
        <Dataset Name="Base">
            <Trace>
                <Bus Name="cnt16"> <Sig Type="SIG" Name="cnt16:0"/> ... <Sig Type="SIG" Name="cnt16:15"/> </Bus>
                <Sig Type="SIG" Name="pulse"/>
            </Trace>
            <Trigger>
                <TU Serialbits="0" Type="0" ID="1" Sig="(BUS)cnt16[15:0],"/>
                <TU Serialbits="5" Type="1" ID="2" Sig="pulse,"/>                        (serial compare)
                <TE MaxSequence="4" MaxEvnCnt="8" ID="1" Resource="1"/>
            </Trigger>
        </Dataset>
    </Core>
</Project>
```

| Attribute | Values |
|---|---|
| `DesignEntry` | `Schematic/VHDL`, `Schematic/Verilog HDL`, `Schematic/Mixed HDL` (EDIF variants exist). istflow warns if it, or `DesignName` (= the project title), does not match the project |
| `Reveal_sig` | any 32-bit value. The Analyzer compares it with the core (regs 3:007/3:008); the Inserter hands out consecutive numbers per core. revealins uses a CRC of the probe setup |
| `EnableClk_Pri`, `Polarity` | 0 = active high, 1 = active low. POR `EnablePolarity` likewise |
| `Implementation` | 0 = EBR, 1 = DRAM (distributed RAM) |
| `BitTimeStamp` / `hasTimeStamp` | timestamp bits / on |
| `Capture Mode` | 0 single, 1 multiple; `MinSamplesPerTrig` |
| `Event` | final event counter: `CntEnable`, `MaxEventCnt` (8 when off) |
| `TrigOutNetType` | 0 IO, 1 NET, 2 BOTH. `TrigOutNet` is written even when off; default `reveal_debug_<title>_LA<core id>_net` (Tcl Inserter; GUI-made files show `reveal_debug_<core name>_net`) |
| `TU Type` / `Serialbits` | 1 / pattern length for serial compare, else 0 / 0 |
| `TE Resource` | 1 = EBR, 0 = slices |
| POR cores | TU gains `Operator Name Value Radix` and TE gains `Expression Name`: the default trigger is built into the core |

## 4. `.rvs` (settings: default trigger, radix)

```xml
<Project ModBy="Inserter" Name="/abs/path/reveal.rvl" Date="...">        (Name = the .rvl!)
    <Core Name="ins_top_LA0">
        <Setting>
            <Capture SamplesPerTrig="0" NumTrigsCap=""/>
            <Event EventCnt="" CntEnableRun=""/>
            <TrigSetting PreTrgSamples="" AND_ALL="" PostTrgSamples="" TURadix="3"/>
        </Setting>
        <Dataset Name="Base">
            <Trace> <Bus Name="cnt16" Radix="0"> <Sig Name="cnt16:0"/> ... </Bus> <Sig Name="pulse"/> </Trace>
            <Trigger>
                <TU Operator="0" Name="TU1" ID="1" Value="12xx" Radix="3"/>
                <TE Enable="1" Expression="TU1 THEN TU2 #3" Name="TE1" ID="1"/>
            </Trigger>
        </Dataset>
    </Core>
    <Token width="1" type="BOOLEAN" name="RVL_BOOLEAN_flag"> <entry key="false" value="0"/> <entry key="true" value="1"/> </Token>
</Project>
```

- `Operator`: 0 `==`, 1 `!=`, 2 `>`, 3 `>=`, 4 `<`, 5 `<=`, 6 rising edge, 7 falling edge,
  8 serial compare. `Radix`: 0 bin, 1 oct, 2 dec, 3 hex, or a token-set name.
- `Value` holds digits in that radix, without a prefix. The Inserter pads binary values to
  the full TU width; `x` = don't care.
- **istflow takes the TU list from the `.rvs`.** A TU that is missing there is dropped
  silently, so the `.rvs` is not optional.
- The GUI writes `SamplesPerTrig="1"` and the Tcl interface writes `"0"`; both mean "not set".

## 5. Signal naming

- Hierarchy separator `/` (`u_cnt/c`). Bus bits are `name:i` and are listed in **ascending
  index order** whatever the declared direction.
- Trigger units list signals as `(BUS)name[left:right],` in the declared direction, or as
  `name,` for a single bit. The list is comma-terminated.
- **Boolean** signals are 1-bit buses (`(BUS)flag[0:0]`, bit `flag:0`) with a token set; the
  TU value is the token name (`Value="true"`, `Radix="RVL_BOOLEAN_flag"`). `1` is "Value
  is invalid".
- **Integer and enumeration** signals work. The Inserter writes them as buses
  (`<Bus Name="st">` with `st:0`, `st:1`) and puts the encoding into the `.rvs`
  (`<Token type="ENUM" name="RVL_ENUM_st">` with `S_IDLE=00, S_ONE=01, S_TWO=10`,
  Verific's binary encoding in declaration order; `INT` with min/max). A TU on an
  enumeration takes the literal (`Value="S_TWO" Radix="RVL_ENUM_st"`). Checked
  2026-11-24 with Diamond 3.14 on an ECP5 EVN board: a core built by the Inserter (Tcl)
  tracing `st` and `int8` and triggering on `st == S_TWO` goes through istflow, map,
  PAR and bitgen, and the captures are right (`st` 0→1→2→0 after `pulse`, `int8`
  counting). An earlier note here said istflow refused them ("Cannot debug signal,
  type unsupported"); that did not reproduce.
- **2-D arrays and records** are not in the Inserter's signal list: `arr`, `arr[0]`,
  `arr(0)`, `rec`, `rec.a`, `rec/a` all give "does not exist" (Diamond 3.14). Probe
  `std_logic_vector` copies of their elements instead.
- **Groups:** `rvl_trace group` nests `<Bus>` elements (`<Bus Name="ctl"> <Sig pulse/>
  <Bus walk8>…</Bus> </Bus>`) and puts the new bus at the end of the trace list. A renamed
  bus is a `<Bus Name="counter">` holding `u_cnt/c:i` bits.
- **Slices:** the Inserter only adds whole declared ranges (`cnt16[3:0]` = "does not
  exist"), but istflow builds slices. Trace slices (`u_lfsr/q[7:0]`, bits 0..7) also
  survive the Inserter's loader. TU slices (`(BUS)u_cnt/c[3:0],`) are dropped by the
  Inserter on load ("not found in design hierarchy. Removed it"), but istflow builds them and
  they trigger correctly on hardware.

## 6. Design rules (Inserter DRC)

| Item | Rule |
|---|---|
| core name | `[A-Za-z_][A-Za-z0-9_]*`, not the top module name, ≤ 15 cores |
| sample clock | required, 1 bit, not enum/bool/integer, not used as trace or trigger signal |
| sample enable / POR trigger enable | 1 bit |
| buffer depth | 16, 32, … 65536 |
| timestamp bits | log2(depth)+1 … 63 |
| multiple capture: MinSamplesPerTrig | powers of two from max(8, depth/256) to depth/2 |
| trace | 1 … 512 bits |
| trigger signals | 1 … 4096 distinct bits; TUs 1 … 16, each 1 … 256 bits |
| TU value | valid digits for the radix; `x` only with `==`, `!=`, serial and only in bin/oct/hex; must fit the TU width |
| serial compare | a single 1-bit signal; Serialbits = pattern length |
| TEs | 1 … 16; MaxSequence ∈ {1, 2, 4, 8, 16} (**≥ 2 for slice TEs**, forced); MaxEvnCnt ∈ {1, 2, 4, … 65536} |
| expression | syntax (UG), steps ≤ MaxSequence, every `#n`/`##n` ≤ MaxEvnCnt, only TU names. **A renamed TU no longer answers to `TUn`** |
| final event counter | 2, 4, … 65536 |
| trigger out net | identifier, not a design signal name, not reserved |
| EBR | needed ≤ available (LFE5UM5G-85F: 208) |

**EBR estimate** (`INFO - The number of EBRs needed is N`, matched on 157 width × depth
points and all compare cases): the trace buffer (sample width = trace + trigger signals if
included + timestamp) uses the single EBR shape whose depth covers the buffer: 512×36,
1024×18, 2048×9, 4096×4, 8192×2, 16384×1. That makes
`ceil(width / shape width) × ceil(depth / 16384 or the shape depth)` blocks, plus one EBR per
TE with `Resource="1"`. DRAM trace buffers and slice TEs cost no EBR.

## 7. Quirks

- The Inserter refuses to save file names containing `-` ("Invalid file name").
- `rvl_tu set -radix hex -val 12xx` parses the value before the radix applies. Set the
  radix first, then the value.
- Reloading a POR project (`rvl_project open` + save) turns `TE Enable` into 0 in the
  `.rvs`. This happens with Diamond's own files too. It may be related to the POR cores
  that never trigger (protocol.md §8).
- `rvl_project close` / `prj_project close` can segfault `diamondc` after the files are saved.

## 8. Verification of revealins

The test files come from Diamond and are not part of this repository.

- Against a live Diamond: 11 setups built with the Inserter's Tcl
  and with revealins give **identical** `.rvl` and `.rvs` (element by element; Name/Date/
  Reveal_sig ignored). Diamond opens every revealins file, passes its DRC, saves it back
  unchanged, and reports the same EBR count. 5 rule violations are rejected by both.
  Covered: hierarchy, Verilog in VHDL, mixed case, ascending ranges, RTL-only signals,
  boolean tokens, groups/rename, every core option, all operators, serial compare, several
  TEs with sequences/counts/slice, POR, 64K depth. A Verilog-only design was compared too.
- Offline: the same comparison against the recorded
  Diamond files, plus the rules learnt from istflow.
- Hardware: a core described only by revealins (103 trace bits:
  hierarchy, port aliases, a trace slice, ascending VHDL and Verilog buses, mixed case,
  boolean, a grouped bus; TUs with a slice and a boolean), built by Diamond and captured
  with revealctl. All 4 trigger setups fire on the right sample and every bit of every
  signal follows the design's equations on all 512 samples.
- Existing `.rvl` files (scripted and GUI-made) come
  back identical through `revealins import` → `make`, apart from the default `TrigOutNet`
  name and the Analyzer-written `.rvs` fields.
