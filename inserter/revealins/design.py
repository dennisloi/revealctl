"""Signal database from Diamond's synthesis output (LSE).

Input is the implementation directory (e.g. `impl1/`) after "Synthesize Design":
  <title>_<impl>.lsedata          LSE design database: flattened RTL netlist, every net with
                                  its hierarchical name (`u_cnt/c[3]`), registers, top ports
  <title>_<impl>_lattice.synproj  synthesis options: device family, top, HDL source list
  <top>_prim.v                    LSE Verilog netlist: instance -> module mapping (hierarchy)

The netlist tells which signals really exist. The HDL sources (from the .synproj) are only
read for what synthesis loses: range direction, integer/enum/boolean types, the language of
every scope (the Inserter lowercases VHDL names), and signals that synthesis merged into
another net (port connections), which the Inserter still accepts because it inserts at RTL.
"""
import glob
import math
import os
import re

from . import hdl

# names LSE invents or that belong to an already inserted Reveal core
_ARTEFACT = re.compile(r"(^n\d+$|^gnd$|^pwr$|_N_\d+|_keep$|\]_keep|_adj_\d+$|^VCC_net$|^GND_net$)")
_CORE_PATH = re.compile(r"(^|/)(\w*reveal_coretop_instance|\w+hub|reveal_ist_\w*)(/|$)")


class Signal:
    """One probe-able design signal, named the way the Reveal Inserter names it.

    name      hierarchical name, '/'-separated (`u_cnt/c`), VHDL parts lowercased
    width     number of bits
    left/right declared range (None for a plain 1-bit signal): Inserter syntax name[left:right]
    kind      'bit' | 'vector' | 'int' | 'enum' | 'bool'
    tokens    for int/enum/bool: what the Inserter writes into the .rvs <Token> set
    source    'netlist' (exists after synthesis) or 'rtl' (declared, merged/optimised by LSE)
    """

    def __init__(self, name, width=1, left=None, right=None, kind="bit", source="netlist"):
        self.name, self.width, self.left, self.right = name, width, left, right
        self.kind, self.source = kind, source
        self.port = None
        self.is_reg = False
        self.tokens = None          # ('ENUM', [(literal, code)]) / ('INT', lo, hi) / ('BOOLEAN',)
        self.unsupported = None     # reason string
        self.missing_bits = []      # declared bits not present in the netlist
        self.lang = None

    @property
    def is_bus(self):
        return self.left is not None

    @property
    def bits(self):
        """Bit indices in .rvl order (ascending index, whatever the declared direction)."""
        if not self.is_bus:
            return [None]
        lo, hi = sorted((self.left, self.right))
        return list(range(lo, hi + 1))

    def bit_name(self, i):
        return self.name if i is None else f"{self.name}:{i}"

    @property
    def tu_sig(self):
        """How a trigger unit lists it: `(BUS)name[l:r],` or `name,`."""
        return f"(BUS){self.name}[{self.left}:{self.right}]," if self.is_bus else f"{self.name},"

    def describe(self):
        rng = f"[{self.left}:{self.right}]" if self.is_bus else ""
        extra = []
        if self.kind in ("int", "enum"):
            extra.append(self.kind)
        elif self.kind == "bool":
            extra.append("bool")
        if self.port:
            extra.append(self.port)
        if self.is_reg:
            extra.append("reg")
        if self.source == "rtl":
            extra.append("rtl-only")
        if self.missing_bits:
            extra.append(f"{len(self.missing_bits)} bits optimised away")
        if self.unsupported:
            extra.append("UNSUPPORTED: " + self.unsupported)
        return f"{self.name}{rng}", self.width, ", ".join(extra)


class Design:
    def __init__(self):
        self.title = None           # Diamond project title (DesignName)
        self.top = None
        self.family = None          # DeviceFamily, e.g. ECP5UM5G
        self.device = None
        self.synthesis = "lse"
        self.sources = []           # [(path, 'vhdl'|'verilog')]
        self.signals = {}           # name -> Signal
        self.instances = {}         # instance path -> module name
        self.has_core = False       # netlist already contains an inserted Reveal core
        self.clocks = []            # clock nets LSE found
        self.files = {}
        self.warnings = []

    # ------------------------------------------------------------------ queries
    @property
    def entry(self):
        """Design/@DesignEntry as the Inserter writes it."""
        langs = {l for _, l in self.sources}
        if langs == {"vhdl"}:
            return "Schematic/VHDL"
        if langs == {"verilog"}:
            return "Schematic/Verilog HDL"
        return "Schematic/Mixed HDL"

    def lookup(self, name):
        """Resolve a user-given name (exact, or case-insensitive in VHDL scopes)."""
        s = self.signals.get(name)
        if s:
            return s
        low = name.lower()
        cands = [s for n, s in self.signals.items() if n.lower() == low]
        return cands[0] if len(cands) == 1 else None

    def similar(self, name, n=5):
        import difflib
        return difflib.get_close_matches(name, list(self.signals), n=n, cutoff=0.5)

    def usable(self):
        return [s for s in self.signals.values() if not s.unsupported]


# ---------------------------------------------------------------------- loading
def _find(impl_dir, pattern):
    files = sorted(glob.glob(os.path.join(impl_dir, pattern)), key=os.path.getmtime, reverse=True)
    return files[0] if files else None


def _core_file(path):
    """Sources that are not the user's design: Diamond's own libraries and the core files
    istflow generates (its rewritten copy of the top, tmpreveal/<top>.vhd, is kept)."""
    if re.search(r"/(ispfpga|cae_library|module/reveal)/", path):
        return True
    base = os.path.basename(path).lower()
    return "/reveal_workspace/" in path and bool(re.search(r"reveal_coretop|_la\d+_|_gen\.v$|trig_gen", base))


def _parse_synproj(path, d):
    text = open(path, errors="replace").read()
    toks = re.findall(r'"[^"]*"|\S+', text)
    lang, i = None, 0
    while i < len(toks):
        t = toks[i]
        if t.startswith("-"):
            lang = None
            arg = toks[i + 1].strip('"') if i + 1 < len(toks) else ""
            if t == "-a":
                d.family = arg
            elif t == "-d":
                d.device = arg
            elif t == "-top":
                d.top = arg
            elif t == "-ver":
                lang = "verilog"
            elif t == "-vhd":
                lang = "vhdl"
            elif t == "-lib":
                i += 2
                continue
            i += 1 if t in ("-ver", "-vhd") else 2
            continue
        if lang and t.startswith('"'):
            src = t.strip('"')
            if not os.path.isabs(src):                  # relative: to the .synproj (portable copies)
                src = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(path)), src))
            if _core_file(src):                 # Diamond libraries / files of an inserted core
                d.has_core = d.has_core or "/reveal_workspace/" in src
            else:
                d.sources.append((src, lang))
        i += 1


def _parse_prim(path):
    """LSE Verilog netlist -> {module: [(child module, instance name)]}, top module."""
    text = open(path, errors="replace").read()
    mods, top = {}, None
    for m in re.finditer(r"^module\s+(\\\S+\s|\w+)\s*\((.*?)^endmodule", text, re.S | re.M):
        name = m.group(1).strip().lstrip("\\")
        mods[name] = m.group(2)
        top = top or name
    tree = {}
    for name, body in mods.items():
        kids = []
        for im in re.finditer(r"^\s*(\\\S+\s|\w+)\s+(\\\S+\s|\w+)\s*\(", body, re.M):
            mod = im.group(1).strip().lstrip("\\")
            if mod in mods:
                kids.append((mod, im.group(2).strip().lstrip("\\")))
        tree[name] = kids
    return tree, top


def _base_unit(module):
    """`ins_cnt(12)` -> ('ins_cnt', ['12']); Verific's `_uniq_N` suffix dropped."""
    m = re.match(r"([^()]+)(?:\((.*)\))?$", module)
    base = re.sub(r"_uniq_\d+$", "", m.group(1))
    params = [p.strip() for p in m.group(2).split(",")] if m.group(2) else []
    return base, params


def _parse_lsedata(path):
    text = open(path, errors="replace").read()
    top = re.search(r'<top name = "([^"]+)"', text)
    pins = {}
    um = re.search(r"<unit name[^>]*>\s*(?:<!--.*?-->\s*)?<pins>(.*?)</pins>", text, re.S)
    if um:
        for pm in re.finditer(r'<pitem\s+name = "([^"]+)"\s+direction = "(\w+)"', um.group(1)):
            pins[pm.group(1)] = pm.group(2)
    nets = set(re.findall(r'<nitem\s+name = "([^"]+)"', text))
    regs = set(re.findall(r'<reg\s+name = "([^"]+)"', text))
    insts = set(re.findall(r'<instance\s+name = "([^"]+)"\s*/>', text))
    clocks = re.findall(r'<clockitem name = "([^"]+)"', text)
    return (top.group(1) if top else None), pins, nets, regs, insts, clocks


def _bits_needed(lo, hi):
    if lo >= 0:
        return max(1, hi.bit_length())
    return max((-lo - 1).bit_length(), hi.bit_length()) + 1


def load(path):
    """path: implementation directory, or a .lsedata file inside it."""
    d = Design()
    impl = path if os.path.isdir(path) else os.path.dirname(os.path.abspath(path))
    lsedata = path if path.endswith(".lsedata") else _find(impl, "*.lsedata")
    if not lsedata:
        raise FileNotFoundError(f"no .lsedata in {impl}: run 'Synthesize Design' (LSE) first")
    synproj = _find(impl, "*_lattice.synproj")
    prim = _find(impl, "*_prim.v")
    d.files = dict(lsedata=lsedata, synproj=synproj, prim=prim)
    m = re.match(r"(.*)_([^_]+)\.lsedata$", os.path.basename(lsedata))
    d.title = m.group(1) if m else os.path.splitext(os.path.basename(lsedata))[0]
    if synproj:
        _parse_synproj(synproj, d)
    else:
        d.warnings.append("no *_lattice.synproj: device family, sources and VHDL/Verilog types unknown")

    top, pins, nets, regs, insts, clocks = _parse_lsedata(lsedata)
    d.top = d.top or top

    # HDL declarations
    units = {}
    for src, lang in d.sources:
        units.update(hdl.parse_file(src, lang))

    # hierarchy: instance path -> module
    if prim:
        tree, ptop = _parse_prim(prim)

        def walk(mod, prefix):
            for child, inst in tree.get(mod, []):
                p = prefix + inst
                d.instances[p] = child
                walk(child, p + "/")
        walk(ptop, "")
    for i in insts:                       # instances the .lsedata knows but prim.v does not
        d.instances.setdefault(i, None)

    def unit_of(scope):
        if scope == "":
            return units.get((d.top or "").lower()) or units.get(d.top or "")
        mod = d.instances.get(scope)
        if mod is None:
            return None
        base, _ = _base_unit(mod)
        return units.get(base) or units.get(base.lower())

    def generics_of(scope, u):
        env = {}
        if u is None:
            return env
        params = _base_unit(d.instances.get(scope) or "")[1] if scope else []
        for k, (g, default) in enumerate(u.generics):
            v = params[k] if len(params) == len(u.generics) else None
            val = hdl.eval_int(v, env) if v is not None else None
            if val is None:
                val = hdl.eval_int(default, env)
            if val is not None:
                env[g.lower() if u.lang == "vhdl" else g] = val
        return env

    def norm(scope_path):
        """Apply the Inserter's case rule to every part of a hierarchical name."""
        parts = scope_path.split("/")
        out, scope = [], ""
        for p in parts:
            u = unit_of(scope)
            out.append(p.lower() if (u and u.lang == "vhdl") else p)
            scope = (scope + "/" if scope else "") + p
        return "/".join(out)

    # group nets into buses
    buses, singles = {}, set()
    for n in nets:
        if _CORE_PATH.search(n):
            d.has_core = True
            continue
        leaf = n.rsplit("/", 1)[-1]
        if _ARTEFACT.search(leaf):
            continue
        mb = re.match(r"(.*)\[(-?\d+)\]$", n)
        if mb:
            buses.setdefault(mb.group(1), set()).add(int(mb.group(2)))
        else:
            singles.add(n)

    raw = []
    for base, idx in buses.items():
        raw.append((base, idx))
    for s in singles:
        if s not in buses:
            raw.append((s, None))

    seen_decl = set()
    for base, idx in raw:
        scope, _, leaf = base.rpartition("/")
        u = unit_of(scope)
        name = norm(base)
        sig = Signal(name)
        sig.lang = u.lang if u else None
        if re.search(r"\[\d+\]", leaf) or "." in leaf:
            sig.unsupported = ("element of a 2-D array" if re.search(r"\[\d+\]", leaf)
                               else "declared inside a generate block")
        decl = u.find(leaf) if (u and not sig.unsupported) else None
        if decl:
            seen_decl.add((scope, decl.name))
        if idx is not None:
            sig.left, sig.right = max(idx), min(idx)
            sig.width = len(idx)
            sig.kind = "vector"
        if base in regs or any(r == base or r.startswith(base + "_") for r in regs):
            sig.is_reg = True
        if scope == "" and leaf in pins:
            sig.port = pins[leaf]
        if sig.port:
            sig.port = {"input": "in", "output": "out"}.get(sig.port, sig.port)
        if decl:
            _apply_decl(sig, decl, idx, generics_of(scope, u))
        if not sig.unsupported:
            d.signals[name] = sig

    # RTL-declared signals that LSE merged away (e.g. nets only connecting ports)
    scopes = [""] + sorted(p for p in d.instances)
    for scope in scopes:
        u = unit_of(scope)
        if u is None:
            continue
        env = generics_of(scope, u)
        for decl in u.decls.values():
            if (scope, decl.name) in seen_decl:
                continue
            full = (scope + "/" if scope else "") + decl.name
            name = norm(full)
            if name in d.signals:
                continue
            sig = Signal(name, source="rtl")
            sig.lang = u.lang
            sig.port = {"input": "in", "output": "out"}.get(decl.port, decl.port)
            if decl.kind == "array":
                continue
            if not _apply_decl(sig, decl, None, env):
                continue
            d.signals[name] = sig
    d.clocks = [d.lookup(c).name for c in clocks if not _CORE_PATH.search(c) and d.lookup(c)]
    return d


def _apply_decl(sig, decl, idx, env):
    """Complete a Signal from its declaration. Returns False if the width is unknown."""
    if decl.port:
        sig.port = sig.port or decl.port
    if decl.kind == "array":
        sig.unsupported = "2-D array"
        return False
    if decl.kind == "vector":
        l, r = hdl.eval_int(decl.left, env), hdl.eval_int(decl.right, env)
        if l is None or r is None:
            if idx is None:
                return False
            l, r = max(idx), min(idx)
            asc = decl.ascending if decl.ascending is not None else False
            if asc:
                l, r = r, l
        sig.left, sig.right, sig.kind = l, r, "vector"
        sig.width = abs(l - r) + 1
        if idx is not None:
            sig.missing_bits = sorted(set(sig.bits) - set(idx))
        return True
    if decl.kind == "bit":
        if idx is None:
            sig.left = sig.right = None
            sig.width, sig.kind = 1, "bit"
        return True
    if decl.kind == "bool":
        sig.left = sig.right = 0
        sig.width, sig.kind = 1, "bool"
        sig.tokens = ("BOOLEAN",)
        return True
    if decl.kind == "int":
        lo, hi = hdl.eval_int(decl.lo, env), hdl.eval_int(decl.hi, env)
        if lo is None or hi is None:
            lo, hi = -2 ** 31, 2 ** 31 - 1
        w = _bits_needed(lo, hi)
        sig.left, sig.right, sig.width, sig.kind = w - 1, 0, w, "int"
        sig.tokens = ("INT", lo, hi)
        return True
    if decl.kind == "enum":
        n = len(decl.literals)
        w = max(1, math.ceil(math.log2(n))) if n > 1 else 1
        sig.left, sig.right, sig.width, sig.kind = w - 1, 0, w, "enum"
        sig.tokens = ("ENUM", [(lit, format(k, f"0{w}b")) for k, lit in enumerate(decl.literals)])
        return True
    return idx is not None
