# Reveal logic-analyzer JTAG protocol (ECP5, Diamond 3.14)

Reference for `revealctl`. Every statement here comes from recorded Diamond sessions
(151 sessions — 72 distinct setups — over 6 cores) and is verified twice:
revealctl replays each session scan-for-scan with identical data, and revealctl-only
captures on hardware are checked against a test design with known patterns. The recordings
are not part of this repository. The core library itself is encrypted and was not
looked into.

## 1. JTAG layer
- FT2232H MPSSE, TCK 15 MHz, one device on the chain, IR length 8.
- IR `0x32` = ER1, `0x38` = ER2, `0x00` = "reselect" (always followed by `0x38`).
- ER1 (21 bits) is always `0x16` (hub/core select, single core).
- ER2 word, 36 bits, LSB first:
  `[35]` odd parity · `[34]` 1 = read · `[33:32]` 0 · `[31:28]` space · `[27:16]` address · `[15:0]` data.
- Read = scan the word, 6 TCK in Run-Test-Idle, ~1 ms, scan the same word again: TDO
  returns the word with the data field filled in (echo of bits 33:16 + parity checked).
- Bulk transfers are plain ER2 DR scans of N bits (trigger tables, trace readout).
- TAP path (Lattice FTCJTAG, replicated by revealctl): Run-Test-Idle → Select → Capture →
  Exit1 → **Pause** → Exit2 → Shift … Exit1 → Pause → Exit2 → Update → Run-Test-Idle, then
  one more TCK in Run-Test-Idle (none right before the trigger-table scan). revealctl
  also pauses 1 ms after every register write (Diamond's USB round trips take ms anyway).
  Both make revealctl's timing match Diamond's; with the textbook path (Update → RTI →
  next scan) and back-to-back writes, a TU operator change was once seen not to take effect.

## 2. Register map
| space:addr | dir | meaning |
|---|---|---|
| `0:(n-1)00` | W | TU n operator: 0 `==`, 1 `!=`, 2 `>`, 3 `>=`, 4 `<`, 5 `<=`, 6 rising, 7 falling (not written for serial-compare TUs) |
| `0:(n-1)10+k` | W | TU n value, 16-bit word k (LSB word first). Not written for edge operators |
| `0:(n-1)20+k` | W | TU n mask word k: `==`/`!=`/serial: 1 = don't care; edge: 1 = **ignore** bit (= ~value). Not written for `< <= > >=` |
| `1:(t-1)00` | W | TE t: last sequence state (= number of steps − 1) |
| `1:(t-1)03` | W | TE t: bit L = step L uses `##` (consecutive count) |
| `1:(t-1)04` | W | TE t: bit L−1 = step L is entered with `NEXT` |
| `1:(t-1)10+L` | W | TE t: count − 1 of step L (written for every L < MaxSequence) |
| `1:001`, `1:002` | W | written 0 before the table scan |
| `1:005` | R | read before and after the table scan (checksum-like, not interpreted) |
| `2:000` | R/W | read-modify-write: bit 0 = AND all TEs (0 = OR all); other bits kept |
| `2:001` | W | final event counter − 1 (only when the counter is enabled) |
| `2:002` | W | TE enable mask (bit t−1) |
| `3:000` | W | control: 1 arm, 2 stop, 4 acknowledge, 0xB manual trigger, 0 idle |
| `3:000` | R | status: 0 idle, 3 running, 5 complete, 4 acknowledged |
| `3:001` | R/W | pre = samples before the trigger + 5 |
| `3:002` | R/W | post = samples − 1 − pre (must be ≥ 1) |
| `3:003`, `3:004` | R | triggers seen / segments completed |
| `3:005` | R/W | multiple-trigger cores: segments − 1 = depth / samples − 1 |
| `3:006` | R | last write address |
| `3:007`, `3:008` | R | `Reveal_sig` low / high |
| `3:009` | R | magic `A5A5` |
| `3:00A` | R | read around the bulk readout (not interpreted) |
| `3:100` | R | bit k = segment k had its pre-trigger part filled before its trigger |
| `3:200+k` | R | buffer address of segment k's sample at index `pre` |
| `8:000` | W | start of trace readout (then one bulk scan) |

## 3. Trigger expressions
- Parsing (Reveal User Guide): `& | ^` equal precedence, **left to right**; `!` binds
  tighter; `THEN`/`NEXT` split the expression into sequence steps; `#n`/`##n` after a
  single TU or a parenthesised group; constants `(1)`/`(0)`. Confirmed: `TU2 | TU3 & TU4`
  = `(TU2 | TU3) & TU4`.
- One table per TE, all sent in **one** ER2 scan, TE1 in the low bits. TE t has
  `sb = ceil(log2(MaxSequence))` state bits and `2^(nTU + sb)` entries;
  entry `(tus << sb) | s` = step s evaluated for the TU-match vector `tus` (bit n−1 = TUn).
  A disabled TE gets an all-zero table and zero registers.
- Counters, `##` and `NEXT` live only in the `1:` registers above; the table is the same.
  `TU1 THEN (1)#10` triggers exactly 10 samples after TU1 (hardware).

## 4. Session sequences (as Diamond sends them)
- **Connect:** TLR reset, ER1, reselect ×2, RD `2:000`, reselect, WR `2:000`=0,
  RD `3:000` (POR cores: twice), WR `3:000`=0, RD `3:009`, `3:007`, `3:008`.
  POR core already running/complete (`3:000` = 3/5): only RD `3:007/008`, no setup.
- **Configure:** TUs (op, then value/mask per word), TE registers per TE, RD `1:005`,
  WR `1:002`, `1:001`, table scan, RD `1:005`, [WR `2:001`], WR `2:002`, RMW `2:000`,
  [WR `3:005`], WR `3:001`, `3:002`.
- **Arm:** ER1, reselect, WR `3:000`=1.
- **Poll:** ER1, RD `3:000`, reselect, RD `3:003`, reselect, RD `3:004`.
  Manual trigger: inside a poll, after RD `3:000`: RD `3:000` again, WR `3:000`=0xB.
- **Complete** when `3:004` ≥ number of segments: RD `3:000` ×2, WR 4, reselect, RD `3:000`,
  reselect, WR 4, reselect.
  **Enough triggers** (multiple-trigger, `3:004` ≥ requested < segments) or user stop with
  triggers: RD `3:000`, reselect, RD `3:000`, reselect, WR 2 (or 4 if that read was 5), reselect.
  Stop without any trigger: WR `3:000`=2 only.
- **Readout:** RD `3:003`, `3:004`, `3:006`, `3:005`, `3:00A`, reselect, WR `8:000`,
  bulk scan of `triggers × samples × width` bits, RD `3:00A` ×2, `3:001`, `3:002`,
  then per segment k: RD `3:100`, RD `3:200+k`.

## 5. Trace data
- Sample s, bit b at bulk bit `s*width + b`. Sample word, LSB first:
  trace signals (`.rvl` `<Trace>` order, buses LSB first) · trigger signals if
  "include trigger signals" (TU order, each signal once) · timestamp (BitTimeStamp bits).
- Segment k = samples `k*S … k*S+S−1`. Oldest sample at `k*S + ((3:20k − pre) mod S)`;
  the trigger is at index `pre − 5`.
- Segment not filled before its trigger (`3:100` bit k = 0): only addresses
  `k*S … k*S + (3:20k mod S) + post` are valid; trigger at `(3:20k mod S) − 5`.
- Timestamp = free-running sample-clock count (counts every clock, also with sample enable).
- The core always fills **all** segments; the host decides how many triggers it wants and
  stops the core (WR 2) once `3:004` reaches that number.

## 6. Analyzer option semantics
- Trigger position presets: pre = S/16, center = S/2, post = min(S − S/16, S − 7);
  user positions 0 … S − 7.
- Samples per trigger: power of two, MinSamplesPerTrig … depth; triggers × samples ≤ depth.
- Serial compare (Inserter-only operator): value is the bit pattern, first character =
  earliest clock; TU width in the core = Serialbits.

## 7. Build flow facts (istflow)
- The TU list is taken from the companion `.rvs`; TUs missing there are dropped silently.
- `Reveal_sig` is copied verbatim from the `.rvl`.
- POR cores need the default trigger (TU `Value`, TE `Expression`) in the `.rvl`.

## 8. Not working / not covered
- **Core quirk (Diamond too):** `TU1 THEN (1)#10` on the V1 test core occasionally fires
  6–10 samples after a `pulse` edge (a TU not in the expression) instead of after TU1:
  Diamond 2/60 sessions, revealctl 3/60, same signature (e.g. trigger at cnt16 = 0x2006).
  The trigger table checksum (1:005) is unchanged in those runs, so the setup arrives intact.
- **POR:** the core reports "running" after power-up but never triggers, neither for
  Diamond nor for revealctl (identical traffic). Needs a GUI-built POR core to compare.
- Multiple cores per design, multi-device chains, SERDES debug, token sets (named values:
  revealctl takes literal values instead).
