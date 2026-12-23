"""Design rule check, the Reveal Inserter's rules (Diamond 3.14 ispfpga/msgdata/inserter.xml,
limits confirmed with the Inserter's own `rvl_project run -drc`).

check(design, core) -> list of (severity, message); severity 'error' | 'warning' | 'info'.
"""
import math
import re

DEPTHS = [2 ** i for i in range(4, 17)]                    # 16 .. 65536
MAX_SEQ = (1, 2, 4, 8, 16)
MAX_CNT = [2 ** i for i in range(17)]                      # 1 .. 65536
FINAL_CNT = [2 ** i for i in range(1, 17)]                 # 2 .. 65536
NAME = re.compile(r"[A-Za-z_][A-Za-z0-9_]*$")

# EBR blocks per device (sysMEM, 18 kbit each) for the resource estimate
EBR_COUNT = {"LFE5U-12F": 32, "LFE5U-25F": 56, "LFE5U-45F": 108, "LFE5U-85F": 208,
             "LFE5UM-25F": 56, "LFE5UM-45F": 108, "LFE5UM-85F": 208,
             "LFE5UM5G-25F": 56, "LFE5UM5G-45F": 108, "LFE5UM5G-85F": 208}
# trace RAM: the Inserter takes the one EBR shape whose depth covers the buffer
# (measured with rvl_project run -drc over widths 1..100 x depths 16..65536)
EBR_SHAPES = [(512, 36), (1024, 18), (2048, 9), (4096, 4), (8192, 2), (16384, 1)]


def trace_width(core):
    w = sum(t.width for t in core.trace)
    return w


def trigger_signals(core):
    """Distinct trigger bits (a signal used by two TUs is counted once)."""
    bits = set()
    for tu in core.tus:
        for r in tu.refs:
            for b in r.bits:
                bits.add((r.name, b))
    return bits


def sample_width(core):
    w = trace_width(core)
    if core.include_trigger:
        w += len(trigger_signals(core))
    return w + core.timestamp


def ebr_estimate(core):
    """EBR blocks: trace buffer + 1 per TE table kept in EBR. Same number as the
    Inserter's 'The number of EBRs needed is N'."""
    n = 0
    if not core.dram:
        w, d = sample_width(core), core.depth
        sd, sw = next((x for x in EBR_SHAPES if x[0] >= d), EBR_SHAPES[-1])
        n = math.ceil(w / sw) * math.ceil(d / sd)
    return n + sum(1 for t in core.tes if t.ebr)


def check(design, core):
    out = list(core.problems)
    err = lambda m: out.append(("error", m))         # noqa: E731
    warn = lambda m: out.append(("warning", m))      # noqa: E731

    # core
    if not NAME.match(core.name or ""):
        err(f"core name '{core.name}' contains invalid characters ([A-Za-z_][A-Za-z0-9_]*)")
    if design.top and core.name.lower() == design.top.lower():
        err(f"core name '{core.name}' is the same as the design module name")
    # clock / enables
    if core.clock is None:
        err("sample clock signal is not specified")
    elif core.clock.width != 1:
        err(f"sample clock '{core.clock}' is not a one-bit signal")
    if core.sample_enable and core.sample_enable[0].width != 1:
        err(f"sample enable '{core.sample_enable[0]}' is not a one-bit signal")
    if core.por and core.por[0].width != 1:
        err(f"POR trigger enable '{core.por[0]}' is not a one-bit signal")
    # buffer
    if core.depth not in DEPTHS:
        err(f"buffer depth {core.depth} must be one of 16, 32, ... 65536")
    if core.timestamp:
        lo = int(math.log2(core.depth)) + 1 if core.depth in DEPTHS else 5
        if not lo <= core.timestamp <= 63:
            err(f"timestamp bits must be {lo} .. 63 for depth {core.depth}")
    if core.multiple:
        allowed = [m for m in (2 ** i for i in range(3, 17)) if max(8, core.depth // 256) <= m <= core.depth // 2]
        if core.min_samples not in allowed:
            err(f"min_samples must be one of {', '.join(map(str, allowed))} for depth {core.depth}")
    # trace
    tw = trace_width(core)
    if not 1 <= tw <= 512:
        err(f"the number of trace signals should be between 1 and 512 (got {tw})")
    names = []
    for t in core.trace:
        refs = t.refs if hasattr(t, "refs") else [t]
        for r in refs:
            if core.clock and r.name == core.clock.name:
                err("cannot use the sample clock signal as trace signal")
            for b in r.bits:
                if (r.name, b) in names:
                    err(f"trace: {r.sig.bit_name(b)} is listed twice")
                names.append((r.name, b))
        if hasattr(t, "refs"):
            if not NAME.match(t.name):
                err(f"trace bus name '{t.name}' contains invalid characters")
            if design.lookup(t.name) and not (len(t.refs) == 1 and t.refs[0].name == t.name):
                err(f"cannot name a trace bus '{t.name}' like a design signal")
    # trigger units
    if not 1 <= len(core.tus) <= 16:
        err(f"the number of TUs should be between 1 and 16 (got {len(core.tus)})")
    ts = len(trigger_signals(core))
    if core.tus and not 1 <= ts <= 4096:
        err(f"the number of trigger signals should be between 1 and 4096 (got {ts})")
    seen = set()
    for tu in core.tus:
        if not NAME.match(tu.name):
            err(f"TU name '{tu.name}' contains invalid characters")
        if tu.name.upper() in seen:
            err(f"TU name '{tu.name}' is used twice")
        seen.add(tu.name.upper())
        if not 1 <= tu.width <= 256:
            err(f"TU '{tu.name}': the number of signals should be between 1 and 256 (got {tu.width})")
        for r in tu.refs:
            if core.clock and r.name == core.clock.name:
                err(f"TU '{tu.name}': cannot use the sample clock signal as trigger signal")
    # trigger expressions
    if not 1 <= len(core.tes) <= 16:
        err(f"the number of TEs should be between 1 and 16 (got {len(core.tes)})")
    from . import expr as ex
    seen = set()
    for te in core.tes:
        if not NAME.match(te.name):
            err(f"TE name '{te.name}' contains invalid characters")
        if te.name.upper() in seen | {t.name.upper() for t in core.tus}:
            err(f"TE name '{te.name}' is already used")
        seen.add(te.name.upper())
        if te.max_sequence not in MAX_SEQ:
            err(f"TE '{te.name}': max_sequence must be 1, 2, 4, 8 or 16")
        if te.max_count not in MAX_CNT:
            err(f"TE '{te.name}': max_count must be 1, 2, 4, ... 65536")
        try:
            steps, cnt, _ = ex.check(te.expr, [u.name for u in core.tus])
            if steps > te.max_sequence:
                err(f"TE '{te.name}': the sequence depth ({steps}) is over the maximum sequence depth "
                    f"({te.max_sequence})")
            if cnt > te.max_count:
                err(f"TE '{te.name}': the event counter ({cnt}) is over the maximum event counter ({te.max_count})")
        except ex.ExprError:
            pass                            # already reported while loading
    if core.final_counter and core.final_counter not in FINAL_CNT:
        err("final_counter must be 2, 4, 8, ... 65536 (0 = off)")
    # trigger out
    if core.trigger_out:
        n = core.trigger_out["net"]
        if not NAME.match(n):
            err(f"trigger out net '{n}' contains invalid characters")
        elif design.lookup(n):
            err(f"trigger out net '{n}' is the same as a signal in the design")
    # resources
    ebr = ebr_estimate(core)
    avail = EBR_COUNT.get(design.device)
    if avail and ebr > avail:
        err(f"the number of EBRs needed ({ebr}) exceeds the number available ({avail})")
    out.append(("info", f"sample width {sample_width(core)} bits x {core.depth}; about {ebr} EBR"
                + (f" of {avail}" if avail else "")))
    if design.has_core:
        warn("the netlist was synthesized WITH a Reveal core: names may be missing or wrong; "
             "run 'revealins synth <project>.ldf' for a clean netlist")
    return out
