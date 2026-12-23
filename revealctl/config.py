"""Core configuration (.rvl), analyzer settings (.rvs/.rva), trigger values.

The .rvl (Reveal Inserter) fixes the hardware: trace signals, trigger units, trigger
expressions' resources, buffer depth and options. The .rvs (Reveal Analyzer settings)
holds the run-time trigger setup, which revealctl can also take from the command line.
"""
import re
import xml.etree.ElementTree as ET
from dataclasses import dataclass, field

# TU operator codes (register 0:n00), verified against Diamond 3.14 (docs/protocol.md)
OP_EQ, OP_NE, OP_GT, OP_GE, OP_LT, OP_LE, OP_RISE, OP_FALL, OP_SERIAL = range(9)
OPERATORS = {
    "==": OP_EQ, "eq": OP_EQ, "!=": OP_NE, "ne": OP_NE,
    ">": OP_GT, "gt": OP_GT, ">=": OP_GE, "ge": OP_GE,
    "<": OP_LT, "lt": OP_LT, "<=": OP_LE, "le": OP_LE,
    "rise": OP_RISE, "rising": OP_RISE, "rising edge": OP_RISE, "posedge": OP_RISE, ".re.": OP_RISE,
    "fall": OP_FALL, "falling": OP_FALL, "falling edge": OP_FALL, "negedge": OP_FALL, ".fe.": OP_FALL,
    "serial": OP_SERIAL, "serial compare": OP_SERIAL, ".sc.": OP_SERIAL,
}
OP_NAMES = {OP_EQ: "==", OP_NE: "!=", OP_GT: ">", OP_GE: ">=", OP_LT: "<", OP_LE: "<=",
            OP_RISE: "rising edge", OP_FALL: "falling edge", OP_SERIAL: "serial compare"}
EDGE_OPS = (OP_RISE, OP_FALL)
MASK_OPS = (OP_EQ, OP_NE, OP_SERIAL)       # operators that accept x (don't care)
RADIX = {0: "bin", 1: "oct", 2: "dec", 3: "hex"}


@dataclass
class TraceSignal:
    name: str
    bits: list          # trace bit index per signal bit, LSB first


@dataclass
class TriggerUnit:
    id: int
    width: int          # compare width (serial compare: number of serial bits)
    signals: str
    name: str = ""
    serial: int = 0     # serial-compare TU (fixed in the Inserter)
    op: int = OP_EQ
    value: int = 0
    mask: int = 0       # 1 = don't care (==, !=, serial); edge ops: 1 = watch this bit


@dataclass
class TriggerExpr:
    id: int
    max_seq: int = 1
    max_cnt: int = 1
    resource: int = 1   # 1 = EBR, 0 = slices
    name: str = ""
    expr: str = ""
    enable: bool = False


@dataclass
class Core:
    name: str
    id: int
    signature: int
    depth: int
    width: int                       # user trace bits
    trace: list = field(default_factory=list)
    tus: list = field(default_factory=list)
    tes: list = field(default_factory=list)
    capture_mode: int = 0            # 1 = multiple trigger capture
    min_samples: int = 8
    event_cnt: int = 0               # final event counter maximum (0 = not built)
    timestamp: int = 0               # timestamp bits (0 = none)
    inc_trig: bool = False           # trigger signals appended to the trace
    trig_signals: list = field(default_factory=list)   # [(name, width)] in TU order (inc_trig)
    sample_enable: bool = False
    por: bool = False

    @property
    def trig_width(self):
        return sum(w for _, w in self.trig_signals) if self.inc_trig else 0

    @property
    def sample_width(self):
        """Bits per stored sample: trace, then trigger signals, then timestamp."""
        return self.width + self.trig_width + self.timestamp

    @property
    def n_te(self):
        return len(self.tes)

    @property
    def max_sequence(self):
        return max([t.max_seq for t in self.tes] or [1])


def _int(el, attr, default=0):
    """Integer attribute; missing or empty (the Inserter writes e.g. NumTrigsCap="") -> default."""
    v = el.get(attr, "") if el is not None else ""
    v = v.strip()
    return int(v) if v.lstrip("-").isdigit() else default


def _sig_list(sigs):
    out = []
    for s in filter(None, (x.strip() for x in sigs.split(","))):
        m = re.match(r"\(BUS\)(.*)\[(\d+):(\d+)\]$", s)
        if m:
            out.append((m.group(1), abs(int(m.group(2)) - int(m.group(3))) + 1))
        else:
            out.append((s, 1))
    return out


def load_rvl(path, core_id=0):
    root = ET.parse(path).getroot()
    cores = list(root.iter("Core"))
    match = [c for c in cores if c.get("ID", "0") == str(core_id)]
    if not match:
        raise ValueError(f"{path}: no core with ID {core_id}")
    if len(cores) > 1:
        raise ValueError(f"{path}: {len(cores)} cores - multi-core designs are not supported yet")
    c = match[0]
    st = c.find("Setting")
    tb = st.find("TraceBuffer")
    cap = st.find("Capture")
    ev = st.find("Event")
    clk = st.find("Clock")
    por = st.find("POR")
    core = Core(name=c.get("Name"), id=int(c.get("ID", 0)), signature=int(c.get("Reveal_sig")),
                depth=int(tb.get("BufferDepth")), width=0,
                capture_mode=_int(cap, "Mode", 0) if cap is not None else 0,
                min_samples=_int(cap, "MinSamplesPerTrig", 8) if cap is not None else 8,
                event_cnt=_int(ev, "MaxEventCnt", 0) if ev is not None and ev.get("CntEnable") == "1" else 0,
                timestamp=_int(tb, "BitTimeStamp", 0) if tb.get("hasTimeStamp", "0") == "1" else 0,
                inc_trig=tb.get("IncTrigSig", "0") == "1",
                sample_enable=clk is not None and clk.get("SampleEnable", "0") == "1",
                por=por is not None and por.get("TriggerEnable", "0") == "1")
    bit = 0
    for el in c.find("Dataset/Trace"):
        if el.tag == "Bus":
            # a bus may hold grouped signals and nested buses (Inserter "group"): all bits in
            # document order; a plain bus (all name:i of one signal) is ordered by bit index
            sigs = [m.get("Name") for m in el.iter("Sig")]
            m_all = [re.match(r"(.*):(\d+)$", n) for n in sigs]
            plain = all(m_all) and len({m.group(1) for m in m_all}) == 1
            pos = list(range(bit, bit + len(sigs)))
            bit += len(sigs)
            if plain:
                order = sorted(range(len(sigs)), key=lambda k: int(m_all[k].group(2)))
                pos = [pos[k] for k in order]
            core.trace.append(TraceSignal(el.get("Name"), pos))
        elif el.tag == "Sig":
            core.trace.append(TraceSignal(el.get("Name"), [bit]))
            bit += 1
    core.width = bit
    trig = c.find("Dataset/Trigger")
    seen = []
    for tu in trig.findall("TU"):
        sigs = _sig_list(tu.get("Sig", ""))
        serial = _int(tu, "Serialbits", 0) if tu.get("Type", "0") == "1" else 0
        width = serial or sum(w for _, w in sigs)
        t = TriggerUnit(id=int(tu.get("ID")), width=width, signals=tu.get("Sig", "").rstrip(","),
                        name=tu.get("Name") or f"TU{tu.get('ID')}", serial=serial,
                        op=OP_SERIAL if serial else OP_EQ)
        core.tus.append(t)
    core.tus.sort(key=lambda t: t.id)
    for tu in sorted(trig.findall("TU"), key=lambda x: int(x.get("ID"))):
        for sg in _sig_list(tu.get("Sig", "")):     # trigger signals, first use, TU order
            if sg not in seen:
                seen.append(sg)
    core.trig_signals = seen
    for te in trig.findall("TE"):
        core.tes.append(TriggerExpr(id=int(te.get("ID")), max_seq=_int(te, "MaxSequence", 1),
                                    max_cnt=_int(te, "MaxEvnCnt", 1), resource=_int(te, "Resource", 1),
                                    name=te.get("Name") or f"TE{te.get('ID')}", expr=te.get("Expression", ""),
                                    enable=bool(te.get("Expression"))))
    core.tes.sort(key=lambda t: t.id)
    return core


def parse_value(s, width, radix=None):
    """'0x12_34', '0x12xx', '0b0100xxxx', '0o17', '4660', or a radix-less digit string
    with `radix` (bin/oct/dec/hex, as stored in .rvs). x/X = don't care. Returns (value, mask)."""
    s = s.strip().replace("_", "")
    low = s.lower()
    per = None
    if low.startswith("0x"):
        digits, per = s[2:], 4
    elif low.startswith("0b"):
        digits, per = s[2:], 1
    elif low.startswith("0o"):
        digits, per = s[2:], 3
    elif radix in ("hex", 3):
        digits, per = s, 4
    elif radix in ("oct", 1):
        digits, per = s, 3
    elif radix in ("bin", 0) or (radix is None and re.fullmatch(r"[01xX]+", s) and len(s) == width):
        digits, per = s, 1
    if per is None:
        if not s.isdigit():
            raise ValueError(f"cannot parse value '{s}'")
        v = int(s)
        if v >> width:
            raise ValueError(f"value {s} does not fit in {width} bits")
        return v, 0
    value = mask = 0
    for ch in digits:
        value <<= per
        mask <<= per
        if ch in "xX":
            mask |= (1 << per) - 1
        else:
            value |= int(ch, 16 if per == 4 else 8 if per == 3 else 2)
    if (value | mask) >> width:
        raise ValueError(f"value '{s}' does not fit in {width} bits")
    return value, mask


@dataclass
class Settings:
    """Run-time trigger setup (what the Analyzer's LA Trigger tab holds)."""
    and_all: bool = False
    final_count: int = 0            # 0/1 = off
    samples: int = 0                # samples per trigger (0 = buffer depth)
    triggers: int = 1               # number of triggers (multiple trigger capture)
    position: object = "pre"        # "pre" | "center" | "post" | int (samples before trigger)


def apply_tu(t, op=None, value=None, radix=None):
    if op is not None:
        if t.serial and op != OP_SERIAL:
            raise ValueError(f"{t.name} is a serial-compare TU (operator fixed in the Inserter)")
        if not t.serial and op == OP_SERIAL:
            raise ValueError(f"{t.name}: serial compare must be chosen in the Inserter")
        t.op = op
    if value is not None:
        v, m = parse_value(value, t.width, radix)
        if m and t.op not in MASK_OPS:
            raise ValueError(f"{t.name}: don't-care bits only allowed with ==, != and serial compare")
        if t.op in EDGE_OPS:
            m = 0
        t.value, t.mask = v, m


def load_rvs(path, core):
    """TU operators/values, TE expressions/enables and trigger options from a .rvs."""
    root = ET.parse(path).getroot()
    c = [x for x in root.iter("Core") if x.get("Name") == core.name]
    if not c:
        raise ValueError(f"{path}: no settings for core {core.name}")
    c = c[0]
    s = Settings()
    cap = c.find("Setting/Capture")
    if cap is not None:
        s.samples = _int(cap, "SamplesPerTrig", 0)
        s.triggers = max(1, _int(cap, "NumTrigsCap", 1))
        if s.samples <= 1:
            s.samples = 0
    ev = c.find("Setting/Event")
    if ev is not None and _int(ev, "CntEnableRun") == 1:
        s.final_count = _int(ev, "EventCnt", 0)
    ts = c.find("Setting/TrigSetting")
    if ts is not None:
        s.and_all = _int(ts, "AND_ALL") == 1
    trig = c.find("Dataset/Trigger")
    by_id = {t.id: t for t in core.tus}
    # token sets (boolean signals, named values): Radix="RVL_..." and Value = token name
    tokens = {tk.get("name"): {e.get("key"): e.get("value") for e in tk.findall("entry")}
              for tk in root.findall("Token")}
    for tu in trig.findall("TU"):
        t = by_id.get(int(tu.get("ID")))
        if t is None:
            continue
        t.name = tu.get("Name") or t.name
        value, radix = tu.get("Value", "0"), tu.get("Radix", "0")
        if radix in tokens:
            value, radix = tokens[radix].get(value, value) or "0", "0"
        apply_tu(t, _int(tu, "Operator", 0), value, int(radix) if radix.isdigit() else 0)
    te_by = {t.id: t for t in core.tes}
    for te in trig.findall("TE"):
        t = te_by.get(int(te.get("ID")))
        if t is None:
            continue
        t.name = te.get("Name") or t.name
        t.expr = te.get("Expression", "")
        t.enable = _int(te, "Enable", 1) == 1
    return s
