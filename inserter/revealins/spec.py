"""Probe specification: what to trace and trigger on (TOML or JSON file).

    netlist = "impl1"                       # implementation dir after Synthesize Design
    [core]
    clock = "clk"
    depth = 1024
    trace = ["cnt16", "u_lfsr/r[7:0]", { bus = "status", signals = ["pulse", "flag"] }]
    [[tu]]
    signals = ["cnt16"]
    op = "=="
    value = "0x12xx"
    [[te]]
    expr = "TU1"

See README.md for every key. load() resolves every signal against the Design and returns a
Core ready for drc.check() and rvl.write().
"""
import json
import os
import re
import zlib

OPS = {"==": 0, "!=": 1, ">": 2, ">=": 3, "<": 4, "<=": 5, "rise": 6, "fall": 7, "serial": 8}
OP_ALIASES = {".re.": "rise", "rising": "rise", ".fe.": "fall", "falling": "fall", ".sc.": "serial",
              "serial_compare": "serial", "=": "=="}
RADIX = {"bin": 0, "oct": 1, "dec": 2, "hex": 3}
RADIX_BITS = {0: 1, 1: 3, 3: 4}


class SpecError(ValueError):
    pass


class Ref:
    """A (slice of a) design signal as used in a trace list or a trigger unit."""

    def __init__(self, sig, left=None, right=None):
        self.sig = sig
        if sig.is_bus and left is None:
            left, right = sig.left, sig.right
        self.left, self.right = left, right

    @property
    def name(self):
        return self.sig.name

    @property
    def is_bus(self):
        return self.left is not None

    @property
    def width(self):
        return abs(self.left - self.right) + 1 if self.is_bus else 1

    @property
    def bits(self):
        if not self.is_bus:
            return [None]
        lo, hi = sorted((self.left, self.right))
        return list(range(lo, hi + 1))

    @property
    def full(self):
        return not self.sig.is_bus or (self.left, self.right) == (self.sig.left, self.sig.right)

    @property
    def tu_sig(self):
        return f"(BUS){self.name}[{self.left}:{self.right}]," if self.is_bus else f"{self.name},"

    def __str__(self):
        return f"{self.name}[{self.left}:{self.right}]" if self.is_bus else self.name


class Group:
    """User-defined trace bus: name + list of Refs (Inserter 'group' / 'rename bus')."""

    def __init__(self, name, refs):
        self.name, self.refs = name, refs

    @property
    def width(self):
        return sum(r.width for r in self.refs)


class TU:
    def __init__(self, id, name, refs, op, value, radix, serial=0):
        self.id, self.name, self.refs, self.op = id, name, refs, op
        self.value, self.radix, self.serial = value, radix, serial

    @property
    def width(self):
        return sum(r.width for r in self.refs)


class TE:
    def __init__(self, id, name, expr, max_sequence, max_count, ebr, enabled):
        self.id, self.name, self.expr = id, name, expr
        self.max_sequence, self.max_count, self.ebr, self.enabled = max_sequence, max_count, ebr, enabled


class Core:
    def __init__(self):
        self.name = None
        self.clock = None
        self.depth = 1024
        self.dram = False
        self.timestamp = 0
        self.include_trigger = False
        self.multiple = False
        self.min_samples = 8
        self.sample_enable = None        # (Ref, active_low)
        self.final_counter = 0
        self.radix = 0
        self.trigger_out = None          # dict(net, type, active_low, min_pulse)
        self.por = None                  # (Ref, active_low, triggers)
        self.trace = []                  # Ref | Group
        self.tus, self.tes = [], []
        self.signature = 0
        self.problems = []               # (severity, message) found while resolving names


# ------------------------------------------------------------------ file loading
def read(path):
    text = open(path, "rb").read()
    if path.endswith(".json"):
        return json.loads(text)
    try:
        import tomllib
    except ImportError:                      # Python < 3.11
        try:
            import tomli as tomllib
        except ImportError:
            raise SpecError("TOML needs Python >= 3.11 (or 'pip install tomli'); or use a .json spec")
    return tomllib.loads(text.decode())


def resolve(design, text, core, what):
    """'u_cnt/c', 'u_cnt/c[7:4]', 'MixedCase' -> Ref (None + problem if not found)."""
    t = text.strip()
    m = re.match(r"(.*?)\s*[\[(]\s*(-?\d+)\s*(?::|\s+(?:downto|to)\s+)\s*(-?\d+)\s*[\])]$", t, re.I)
    m1 = re.match(r"(.*?)\s*[\[(]\s*(-?\d+)\s*[\])]$", t) if not m else None
    base = m.group(1) if m else m1.group(1) if m1 else t
    sig = design.lookup(base)
    if sig is None:
        hint = design.similar(base)
        core.problems.append(("error", f"{what}: signal '{base}' not found in the synthesized design"
                              + (f" (similar: {', '.join(hint)})" if hint else "")))
        return None
    # integers and enumerations: buses with a token set, as the Inserter writes them;
    # Diamond 3.14 builds and captures them (checked on hardware)
    if sig.missing_bits:
        core.problems.append(("info", f"{what}: '{sig.name}' bits {sig.missing_bits} are optimised away in the "
                              "netlist; the Inserter taps the RTL, so they are kept"))
    if sig.source == "rtl":
        core.problems.append(("info", f"{what}: '{sig.name}' was merged into another net by synthesis; "
                              "it exists in the RTL, where the core is inserted"))
    if m or m1:
        if not sig.is_bus:
            core.problems.append(("error", f"{what}: '{sig.name}' is a single bit, it has no range"))
            return None
        l = int(m.group(2)) if m else int(m1.group(2))
        r = int(m.group(3)) if m else l
        lo, hi = sorted((sig.left, sig.right))
        if not (lo <= l <= hi and lo <= r <= hi):
            core.problems.append(("error", f"{what}: range [{l}:{r}] outside {sig.name}[{sig.left}:{sig.right}]"))
            return None
        if m and (l > r) != (sig.left > sig.right) and l != r:
            core.problems.append(("error", f"{what}: '{sig.name}' is declared [{sig.left}:{sig.right}]; "
                                  f"write the slice in the same direction"))
            return None
        return Ref(sig, l, r)
    return Ref(sig)


def parse_value(v, width, radix_default, op):
    """'0x12xx' / '0b01x' / '0o17' / '4660' / digits in the default radix -> (digits, radix)."""
    s = str(v).strip().replace("_", "")
    low = s.lower()
    if low in ("true", "false"):
        s = low = "0b1" if low == "true" else "0b0"
    if low.startswith("0x"):
        digits, radix = s[2:], 3
    elif low.startswith("0b"):
        digits, radix = s[2:], 0
    elif low.startswith("0o"):
        digits, radix = s[2:], 1
    elif low.startswith("0d"):
        digits, radix = s[2:], 2
    elif isinstance(v, int):
        digits, radix = str(v), 2
    else:
        digits, radix = s, radix_default
    digits = digits.lower()
    ok = {0: "01x", 1: "01234567x", 2: "0123456789", 3: "0123456789abcdefx"}[radix]
    if not digits or any(c not in ok for c in digits):
        raise SpecError(f"value '{v}' is not valid in radix {[k for k, n in RADIX.items() if n == radix][0]}"
                        " (write 0x.., 0b.., 0o.. or 0d.., or a TOML integer for decimal)")
    if "x" in digits and op not in ("==", "!=", "serial"):
        raise SpecError(f"value '{v}': don't care bits only work with ==, != and serial compare")
    if op == "serial":
        if radix != 0:
            raise SpecError("serial compare values are binary patterns (first character = earliest clock)")
        return digits, 0
    hi = int(digits.replace("x", {0: "1", 1: "7", 3: "f"}.get(radix, "9")), {0: 2, 1: 8, 2: 10, 3: 16}[radix])
    if hi >> width:
        raise SpecError(f"value '{v}' does not fit in {width} bits")
    if radix == 0:
        digits = digits.rjust(width, "0")       # the Inserter stores binary values full width
    return digits, radix


def _bool(x):
    if isinstance(x, str):
        return x.lower() in ("1", "true", "yes", "on")
    return bool(x)


def _pow2_at_least(n, choices):
    for c in choices:
        if c >= n:
            return c
    return None


def build(design, spec):
    c = Core()
    cs = dict(spec.get("core", {}))
    unknown = set(cs) - {"name", "clock", "depth", "memory", "timestamp", "include_trigger", "capture",
                         "min_samples", "sample_enable", "final_counter", "radix", "trigger_out", "por",
                         "signature", "trace"}
    for k in sorted(unknown):
        c.problems.append(("error", f"[core]: unknown key '{k}'"))
    c.name = cs.get("name") or f"{design.top}_LA0"
    if cs.get("clock"):
        c.clock = resolve(design, cs["clock"], c, "clock")
    c.depth = int(cs.get("depth", 1024))
    mem = str(cs.get("memory", "EBR")).upper()
    if mem not in ("EBR", "DRAM"):
        c.problems.append(("error", f"memory must be EBR or DRAM, not {mem}"))
    c.dram = mem == "DRAM"
    ts = cs.get("timestamp", 0)
    c.timestamp = int(ts) if not isinstance(ts, bool) else (0 if not ts else c.depth.bit_length())
    c.include_trigger = _bool(cs.get("include_trigger", False))
    cap = str(cs.get("capture", "single")).lower()
    if cap not in ("single", "multiple"):
        c.problems.append(("error", f"capture must be single or multiple, not {cap}"))
    c.multiple = cap == "multiple"
    c.min_samples = int(cs.get("min_samples", 8 if c.depth < 2048 else max(8, c.depth // 256)))
    se = cs.get("sample_enable")
    if se:
        low = se.startswith("!")
        r = resolve(design, se.lstrip("!"), c, "sample_enable")
        if r:
            c.sample_enable = (r, low)
    c.final_counter = int(cs.get("final_counter", 0))
    rad = str(cs.get("radix", "bin")).lower()
    if rad not in RADIX:
        c.problems.append(("error", f"radix must be one of {', '.join(RADIX)}"))
    c.radix = RADIX.get(rad, 0)
    to = cs.get("trigger_out")
    if to:
        t = str(to.get("type", "NET")).upper()
        if t not in ("IO", "NET", "BOTH"):
            c.problems.append(("error", "trigger_out.type must be IO, NET or BOTH"))
        c.trigger_out = dict(net=to.get("net") or f"reveal_debug_{design.title}_LA0_net", type=t,
                             active_low=_bool(to.get("active_low", False)), min_pulse=int(to.get("min_pulse", 0)))
    por = cs.get("por")
    if por:
        r = resolve(design, str(por.get("enable", "")).lstrip("!"), c, "por.enable") if por.get("enable") else None
        if por.get("enable") and r:
            c.por = (r, _bool(por.get("active_low", False)) or str(por["enable"]).startswith("!"),
                     int(por.get("triggers", 1)))
        elif not por.get("enable"):
            c.problems.append(("error", "por needs an 'enable' signal"))
    for item in cs.get("trace", spec.get("trace", [])):
        if isinstance(item, dict):
            refs = [r for r in (resolve(design, s, c, f"trace bus '{item.get('bus')}'")
                                for s in item.get("signals", [])) if r]
            if not item.get("bus"):
                c.problems.append(("error", "a trace group needs a 'bus' name"))
            elif refs:
                c.trace.append(Group(item["bus"], refs))
        else:
            r = resolve(design, item, c, "trace")
            if r:
                c.trace.append(r)

    tus = spec.get("tu", [])
    for k, t in enumerate(tus):
        name = t.get("name") or f"TU{k + 1}"
        sigs = t.get("signals", t.get("signal", []))
        if isinstance(sigs, str):
            sigs = [sigs]
        refs = [r for r in (resolve(design, s, c, name) for s in sigs) if r]
        op = str(t.get("op", "==")).lower()
        op = OP_ALIASES.get(op, op)
        if op not in OPS:
            c.problems.append(("error", f"{name}: unknown operator '{t.get('op')}' (use {', '.join(OPS)})"))
            op = "=="
        width = sum(r.width for r in refs)
        serial = 0
        if op == "serial":
            if len(refs) != 1 or width != 1:
                c.problems.append(("error", f"{name}: serial compare needs exactly one 1-bit signal"))
        tr = RADIX.get(str(t.get("radix", "")).lower(), c.radix)
        default = ("1" * width if op in ("rise", "fall") else "0" * width) if op != "serial" else None
        val = t.get("value", default)
        # a TU on a whole enumeration: a literal as the value is its code
        lits = None
        if len(refs) == 1 and refs[0].full and op != "serial" and refs[0].sig.tokens and refs[0].sig.tokens[0] == "ENUM":
            lits = refs[0].sig.tokens[1]
            hit = [code for lit, code in lits if isinstance(val, str) and lit.lower() == val.strip().lower()]
            if hit:
                val = "0b" + hit[0]
        if val is None:
            c.problems.append(("error", f"{name}: serial compare needs a 'value' (bit pattern)"))
            val, radix = "", 0
        else:
            try:
                val, radix = parse_value(val, width or 1, 0 if val == default else tr, op)
            except SpecError as e:
                c.problems.append(("error", f"{name}: {e}"))
                val, radix = "", 0
        if op == "serial":
            serial = len(val)
        if len(refs) == 1 and refs[0].sig.kind == "bool" and op != "serial" and val:
            val = "true" if val.strip("0") else "false"     # token radix: the value is the token name
        if lits and val:
            try:
                n = int(val, [2, 8, 10, 16][min(radix, 3)])
                val = next((lit for lit, code in lits if int(code, 2) == n), val)   # the literal's name
            except ValueError:
                pass
        c.tus.append(TU(k + 1, name, refs, OPS[op], val, radix, serial))
    tes = spec.get("te", [{"expr": "TU1"}] if tus else [])
    from . import expr as ex
    for k, t in enumerate(tes):
        name = t.get("name") or f"TE{k + 1}"
        e = t.get("expr", t.get("expression", ""))
        steps, cnt = 1, 1
        try:
            steps, cnt, _ = ex.check(e, [u.name for u in c.tus])     # a renamed TU loses its TUn name
        except ex.ExprError as err:
            c.problems.append(("error", f"{name}: expression '{e}': {err}"))
        ms = t.get("max_sequence") or _pow2_at_least(steps, (1, 2, 4, 8, 16)) or 16
        mc = t.get("max_count") or _pow2_at_least(cnt, [2 ** i for i in range(17)]) or 65536
        mem = str(t.get("memory", "EBR")).upper()
        if mem not in ("EBR", "SLICE"):
            c.problems.append(("error", f"{name}: memory must be EBR or slice"))
        if mem == "SLICE" and int(ms) < 2:
            ms = 2                          # the Inserter forces slice-based TEs to MaxSequence >= 2
        c.tes.append(TE(k + 1, name, e, int(ms), int(mc), mem == "EBR", _bool(t.get("enabled", True))))
    c.signature = int(cs.get("signature", 0)) or signature(c)
    return c


def signature(core):
    """Reveal_sig: any 32-bit value; the Analyzer compares it with the core's register
    3:007/3:008 to detect a stale .rvl. Derived from the probe setup so that identical
    setups give identical files (the Inserter uses an incrementing counter)."""
    key = [core.name, core.depth, core.dram, core.timestamp, core.include_trigger, core.multiple,
           [str(r) if isinstance(r, Ref) else (r.name, [str(x) for x in r.refs]) for r in core.trace],
           [(u.name, [str(r) for r in u.refs], u.serial) for u in core.tus],
           [(t.max_sequence, t.max_count, t.ebr) for t in core.tes]]
    return (zlib.crc32(repr(key).encode()) & 0x7FFFFFFF) or 1


def load(design, path):
    spec = read(path)
    return build(design, spec), spec


def netlist_path(spec, spec_path):
    n = spec.get("netlist")
    if not n:
        return None
    return n if os.path.isabs(n) else os.path.join(os.path.dirname(os.path.abspath(spec_path)), n)
