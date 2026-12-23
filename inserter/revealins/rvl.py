"""Write (and read back) Reveal Inserter project files.

.rvl  the Inserter project: core settings, trace list, trigger units/expressions as
      hardware resources. istflow builds the core from it.
.rvs  the companion settings file: TU operators/values, TE expressions, radix. istflow
      takes the TU list from here (TUs missing in the .rvs are silently dropped) and the
      Analyzer loads its default trigger setup from it.

Layout, attribute order and defaults are those of Diamond 3.14's Inserter (rvl_project save).
"""
import datetime
import os
import re
import xml.etree.ElementTree as ET
from xml.sax.saxutils import escape

from .spec import Group, OPS, RADIX

IP_VERSION = "1_6_042617"


def _a(v):
    return escape(str(v), {'"': "&quot;"})


def _token_name(sig):
    if sig.tokens is None:
        return None
    return f"RVL_{sig.tokens[0]}_{sig.name.replace('/', '_')}"


def _trace_xml(core, settings):
    """Trace list; settings=True for the .rvs flavour (Radix attrs, no Type)."""
    lines = []

    def sig(name, ind):
        lines.append(" " * ind + (f'<Sig Name="{_a(name)}"/>' if settings else f'<Sig Type="SIG" Name="{_a(name)}"/>'))

    def bus_open(name, radix, ind):
        lines.append(" " * ind + (f'<Bus Name="{_a(name)}" Radix="{_a(radix)}">' if settings
                                  else f'<Bus Name="{_a(name)}">'))

    def ref(r, ind, bus_name=None):
        if r.is_bus:
            bus_open(bus_name or r.name, (_token_name(r.sig) if r.full else None) or "0", ind)
            for b in r.bits:
                sig(r.sig.bit_name(b), ind + 4)
            lines.append(" " * ind + "</Bus>")
        else:
            sig(r.name, ind)

    for t in core.trace:
        if isinstance(t, Group):
            if len(t.refs) == 1 and t.refs[0].is_bus:          # a renamed bus
                ref(t.refs[0], 16, t.name)
                continue
            bus_open(t.name, "0", 16)
            for r in t.refs:
                ref(r, 20)
            lines.append(" " * 16 + "</Bus>")
        else:
            ref(t, 16)
    return lines


def default_trigout(design, core_id=0):
    """The Inserter's default trigger-out net name (also written when trigger out is off)."""
    return f"reveal_debug_{design.title}_LA{core_id}_net"


def tu_radix(tu):
    if len(tu.refs) == 1 and tu.refs[0].full and tu.refs[0].sig.tokens and tu.serial == 0:
        return _token_name(tu.refs[0].sig)
    return str(tu.radix)


def rvl_text(design, core, path, date=None):
    date = date or datetime.date.today().isoformat()
    se = core.sample_enable
    to = core.trigger_out or {}
    por = core.por
    out = [f'<Project ModBy="Inserter" SigType="0" Name="{_a(os.path.abspath(path))}" Date="{date}">',
           f'    <IP Version="{IP_VERSION}"/>',
           f'    <Design DesignEntry="{_a(design.entry)}" Synthesis="{_a(design.synthesis)}" '
           f'DeviceFamily="{_a(design.family or "")}" DesignName="{_a(design.title)}"/>',
           f'    <Core InsertDataset="0" Insert="1" Reveal_sig="{core.signature}" Name="{_a(core.name)}" ID="0">',
           "        <Setting>",
           f'            <Clock SampleClk="{_a(core.clock.name if core.clock else "")}" SampleEnable="{int(bool(se))}" '
           f'EnableClk="{_a(se[0].name if se else "")}" EnableClk_Pri="{int(se[1]) if se else 0}"/>',
           f'            <TraceBuffer Implementation="{int(core.dram)}" BitTimeStamp="{core.timestamp}" '
           f'hasTimeStamp="{int(bool(core.timestamp))}" IncTrigSig="{int(core.include_trigger)}" '
           f'BufferDepth="{core.depth}"/>',
           f'            <Capture Mode="{int(core.multiple)}" MinSamplesPerTrig="{core.min_samples}"/>']
    if por:
        out.append(f'            <POR TriggerEnable="1" EnableSignal="{_a(por[0].name)}" '
                   f'EnablePolarity="{int(por[1])}" NumberOfTrigger="{por[2]}"/>')
    out += [f'            <Event CntEnable="{int(bool(core.final_counter))}" MaxEventCnt="{core.final_counter or 8}"/>',
            f'            <TrigOut Polarity="{int(to.get("active_low", False))}" MinPulseWidth="{to.get("min_pulse", 0)}" '
            f'TrigOutNetType="{ {"IO": 0, "NET": 1, "BOTH": 2}[to.get("type", "NET")] }" '
            f'EnableTrigOut="{int(bool(core.trigger_out))}" '
            f'TrigOutNet="{_a(to.get("net") or default_trigout(design))}"/>',
            '            <DistRAM Disable="0"/>',
            "        </Setting>",
            '        <Dataset Name="Base">',
            "            <Trace>"]
    out += _trace_xml(core, False)
    out += ["            </Trace>", "            <Trigger>"]
    for tu in core.tus:
        sig = "".join(r.tu_sig for r in tu.refs)
        typ = 1 if tu.serial else 0
        if por:     # POR cores arm at power-up: the default trigger must be in the .rvl
            out.append(f'                <TU Operator="{tu.op}" Serialbits="{tu.serial}" Type="{typ}" '
                       f'Name="{_a(tu.name)}" ID="{tu.id}" Sig="{_a(sig)}" Value="{_a(tu.value)}" '
                       f'Radix="{_a(tu_radix(tu))}"/>')
        else:
            out.append(f'                <TU Serialbits="{tu.serial}" Type="{typ}" ID="{tu.id}" Sig="{_a(sig)}"/>')
    for te in core.tes:
        if por:
            out.append(f'                <TE MaxSequence="{te.max_sequence}" MaxEvnCnt="{te.max_count}" '
                       f'Expression="{_a(te.expr)}" Name="{_a(te.name)}" ID="{te.id}" Resource="{int(te.ebr)}"/>')
        else:
            out.append(f'                <TE MaxSequence="{te.max_sequence}" MaxEvnCnt="{te.max_count}" '
                       f'ID="{te.id}" Resource="{int(te.ebr)}"/>')
    out += ["            </Trigger>", "        </Dataset>", "    </Core>", "</Project>", ""]
    return "\n".join(out)


def rvs_text(design, core, path, date=None):
    date = date or datetime.date.today().isoformat()
    out = [f'<Project ModBy="Inserter" Name="{_a(os.path.abspath(path))}" Date="{date}">',
           f'    <Core Name="{_a(core.name)}">',
           "        <Setting>",
           '            <Capture SamplesPerTrig="0" NumTrigsCap=""/>',
           '            <Event EventCnt="" CntEnableRun=""/>',
           f'            <TrigSetting PreTrgSamples="" AND_ALL="" PostTrgSamples="" TURadix="{core.radix}"/>',
           "        </Setting>",
           '        <Dataset Name="Base">',
           "            <Trace>"]
    out += _trace_xml(core, True)
    out += ["            </Trace>", "            <Trigger>"]
    for tu in core.tus:
        out.append(f'                <TU Operator="{tu.op}" Name="{_a(tu.name)}" ID="{tu.id}" '
                   f'Value="{_a(tu.value)}" Radix="{_a(tu_radix(tu))}"/>')
    for te in core.tes:
        out.append(f'                <TE Enable="{int(te.enabled)}" Expression="{_a(te.expr)}" '
                   f'Name="{_a(te.name)}" ID="{te.id}"/>')
    out += ["            </Trigger>", "        </Dataset>", "    </Core>"]
    toks, done = [], set()
    for t in core.trace:
        for r in (t.refs if isinstance(t, Group) else [t]):
            toks.append(r.sig)
    for tu in core.tus:
        toks += [r.sig for r in tu.refs]
    for s in toks:
        name = _token_name(s)
        if not name or name in done:
            continue
        done.add(name)
        out.append(f'    <Token width="{s.width}" type="{s.tokens[0]}" name="{_a(name)}">')
        if s.tokens[0] == "BOOLEAN":
            out += ['        <entry key="false" value="0"/>', '        <entry key="true" value="1"/>']
        elif s.tokens[0] == "INT":
            out += [f'        <entry key="min" value="{s.tokens[1]}"/>', f'        <entry key="max" value="{s.tokens[2]}"/>']
        else:
            out += [f'        <entry key="{_a(k)}" value="{v}"/>' for k, v in s.tokens[1]]
        out.append("    </Token>")
    out += ["</Project>", ""]
    return "\n".join(out)


def write(design, core, rvl_path, date=None):
    rvs_path = os.path.splitext(rvl_path)[0] + ".rvs"
    with open(rvl_path, "w") as f:
        f.write(rvl_text(design, core, rvl_path, date))
    with open(rvs_path, "w") as f:
        f.write(rvs_text(design, core, rvl_path, date))
    return rvl_path, rvs_path


# ------------------------------------------------------------------ import
_OP_NAME = {v: k for k, v in OPS.items()}
_RADIX_NAME = {v: k for k, v in RADIX.items()}


def _trace_items(el):
    """.rvl <Trace> children -> spec trace entries."""
    items = []
    for c in el:
        if c.tag == "Sig":
            items.append(c.get("Name"))
        elif c.tag == "Bus":
            sigs = [s.get("Name") for s in c.findall("Sig")]
            subs = c.findall("Bus")
            bases = {re.sub(r":\d+$", "", s) for s in sigs}
            if not subs and len(bases) == 1:
                base = bases.pop()
                idx = [int(re.search(r":(\d+)$", s).group(1)) for s in sigs if re.search(r":(\d+)$", s)]
                rng = f"{base}[{max(idx)}:{min(idx)}]" if idx else base
                items.append(rng if base == c.get("Name") else {"bus": c.get("Name"), "signals": [rng]})
            else:
                items.append({"bus": c.get("Name"), "signals": [x if isinstance(x, str) else x["signals"][0]
                                                                for x in _trace_items(c)]})
    return items


def read(rvl_path, rvs_path=None):
    """Existing .rvl (+ .rvs) -> spec dict (single core). Bus slices come back as [msb:lsb];
    `revealins make` re-reads the declared direction from the design."""
    rvs_path = rvs_path or os.path.splitext(rvl_path)[0] + ".rvs"
    root = ET.parse(rvl_path).getroot()
    cores = root.findall("Core")
    if len(cores) != 1:
        raise ValueError(f"{rvl_path}: {len(cores)} cores; only single-core projects are supported")
    c = cores[0]
    st = c.find("Setting")
    clk, tb, cap, ev, to, por = (st.find(x) for x in ("Clock", "TraceBuffer", "Capture", "Event", "TrigOut", "POR"))
    core = {"name": c.get("Name"), "clock": clk.get("SampleClk"), "depth": int(tb.get("BufferDepth")),
            "memory": "DRAM" if tb.get("Implementation") == "1" else "EBR",
            "signature": int(c.get("Reveal_sig"))}
    if tb.get("hasTimeStamp") == "1":
        core["timestamp"] = int(tb.get("BitTimeStamp"))
    if tb.get("IncTrigSig") == "1":
        core["include_trigger"] = True
    if cap is not None and cap.get("Mode") == "1":
        core["capture"] = "multiple"
        core["min_samples"] = int(cap.get("MinSamplesPerTrig"))
    if clk.get("SampleEnable") == "1":
        core["sample_enable"] = ("!" if clk.get("EnableClk_Pri") == "1" else "") + clk.get("EnableClk")
    if ev is not None and ev.get("CntEnable") == "1":
        core["final_counter"] = int(ev.get("MaxEventCnt"))
    if to is not None and to.get("EnableTrigOut") == "1":
        core["trigger_out"] = {"net": to.get("TrigOutNet"),
                               "type": {"0": "IO", "1": "NET", "2": "BOTH"}[to.get("TrigOutNetType", "1")],
                               "active_low": to.get("Polarity") == "1", "min_pulse": int(to.get("MinPulseWidth", 0))}
    if por is not None and por.get("TriggerEnable") == "1":
        core["por"] = {"enable": por.get("EnableSignal"), "active_low": por.get("EnablePolarity") == "1",
                       "triggers": int(por.get("NumberOfTrigger", 1))}
    core["trace"] = _trace_items(c.find("Dataset/Trace"))
    settings = {}
    if os.path.exists(rvs_path):
        sr = ET.parse(rvs_path).getroot().find("Core")
        ts = sr.find("Setting/TrigSetting")
        if ts is not None and ts.get("TURadix", "0").isdigit():
            core["radix"] = _RADIX_NAME[int(ts.get("TURadix", "0"))]
        for t in sr.iter("TU"):
            settings[("TU", t.get("ID"))] = t
        for t in sr.iter("TE"):
            settings[("TE", t.get("ID"))] = t
    tus, tes = [], []
    for t in c.find("Dataset/Trigger").findall("TU"):
        s = settings.get(("TU", t.get("ID")), t)
        if por is not None and por.get("TriggerEnable") == "1" and t.get("Value") is not None:
            s = t                       # POR: the default trigger built into the core is the .rvl one
        sigs = []
        for part in filter(None, t.get("Sig", "").split(",")):
            m = re.match(r"\(BUS\)(.*)$", part)
            sigs.append(m.group(1) if m else part)
        op = int(s.get("Operator", "8" if t.get("Type") == "1" else "0"))
        d = {"name": s.get("Name") or f"TU{t.get('ID')}", "signals": sigs, "op": _OP_NAME.get(op, "==")}
        val, rad = s.get("Value"), s.get("Radix", "0")
        if val:
            pre = {"0": "0b", "1": "0o", "2": "", "3": "0x"}.get(rad, "0b")
            d["value"] = pre + val
        tus.append(d)
    for t in c.find("Dataset/Trigger").findall("TE"):
        s = settings.get(("TE", t.get("ID")), t)
        tes.append({"name": s.get("Name") or f"TE{t.get('ID')}", "expr": s.get("Expression", ""),
                    "max_sequence": int(t.get("MaxSequence", 1)), "max_count": int(t.get("MaxEvnCnt", 1)),
                    "memory": "EBR" if t.get("Resource", "1") == "1" else "slice",
                    "enabled": s.get("Enable", "1") == "1"})
    return {"core": core, "tu": tus, "te": tes}


def to_toml(spec, netlist=None):
    """Spec dict -> TOML text (no external writer needed)."""
    def val(v):
        if isinstance(v, bool):
            return "true" if v else "false"
        if isinstance(v, int):
            return str(v)
        if isinstance(v, str):
            return '"' + v.replace("\\", "\\\\").replace('"', '\\"') + '"'
        if isinstance(v, list):
            return "[" + ", ".join(val(x) for x in v) + "]"
        if isinstance(v, dict):
            return "{ " + ", ".join(f"{k} = {val(x)}" for k, x in v.items()) + " }"
        raise TypeError(v)
    out = []
    if netlist:
        out += [f"netlist = {val(netlist)}", ""]
    out.append("[core]")
    for k, v in spec["core"].items():
        if k == "trace":
            continue
        out.append(f"{k} = {val(v)}")
    out.append("trace = [")
    out += [f"    {val(t)}," for t in spec["core"].get("trace", [])]
    out += ["]", ""]
    for sect in ("tu", "te"):
        for t in spec.get(sect, []):
            out.append(f"[[{sect}]]")
            out += [f"{k} = {val(v)}" for k, v in t.items()]
            out.append("")
    return "\n".join(out)
