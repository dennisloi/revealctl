"""Minimal VHDL / Verilog declaration reader.

Not an elaborator: it only collects, per entity/module, the declared ports and signals
with their type, so the netlist-derived signal list can be completed with what synthesis
throws away: range direction (`0 to 7`), integer / enumeration / boolean types and the
enumeration literals, generics, and the language (VHDL names are case-insensitive and the
Reveal Inserter lowercases them).
"""
import re


class Decl:
    """kind: 'bit' | 'vector' | 'int' | 'enum' | 'bool' | 'array' (2-D, unsupported) | 'other'."""

    def __init__(self, name, kind, left=None, right=None, ascending=False, lo=None, hi=None,
                 literals=None, port=None, typename=None):
        self.name, self.kind = name, kind
        self.left, self.right, self.ascending = left, right, ascending     # expressions (str)
        self.lo, self.hi = lo, hi                                          # integer range (str)
        self.literals = literals or []
        self.port = port                                                   # in / out / inout / None
        self.typename = typename

    def __repr__(self):
        return f"Decl({self.name} {self.kind} {self.left}:{self.right} {self.port or ''})"


class Unit:
    def __init__(self, name, lang, path):
        self.name, self.lang, self.path = name, lang, path
        self.decls = {}          # lower-case name -> Decl (VHDL) / exact name (Verilog)
        self.generics = []       # [(name, default expr)]

    def find(self, name):
        if self.lang == "vhdl":
            return self.decls.get(name.lower())
        return self.decls.get(name)


# --------------------------------------------------------------------------- VHDL
_VEC_TYPES = r"(?:std_logic_vector|std_ulogic_vector|unsigned|signed|bit_vector)"


def _strip_vhdl(text):
    return re.sub(r"--[^\n]*", "", text)


def _split_top(s, sep):
    """Split at sep outside parentheses."""
    out, depth, cur = [], 0, ""
    for ch in s:
        if ch == "(":
            depth += 1
        elif ch == ")":
            depth -= 1
        if ch == sep and depth == 0:
            out.append(cur)
            cur = ""
        else:
            cur += ch
    if cur.strip():
        out.append(cur)
    return out


def _paren_block(s, start):
    """s[start] == '(' -> (inside text, index after the matching ')')."""
    depth = 0
    for i in range(start, len(s)):
        if s[i] == "(":
            depth += 1
        elif s[i] == ")":
            depth -= 1
            if depth == 0:
                return s[start + 1:i], i + 1
    return s[start + 1:], len(s)


def _vhdl_type(t, types):
    """Classify a VHDL subtype indication."""
    t = re.sub(r":=.*$", "", t, flags=re.S).strip()
    tl = t.lower()
    m = re.match(_VEC_TYPES + r"\s*\((.*)\)\s*$", tl, re.S)
    if m:
        r = m.group(1)
        m2 = re.match(r"(.*?)\s+(downto|to)\s+(.*)$", r.strip(), re.S)
        if m2:
            return dict(kind="vector", left=m2.group(1).strip(), right=m2.group(3).strip(),
                        ascending=m2.group(2) == "to")
        return dict(kind="other")
    if re.match(r"(std_logic|std_ulogic|bit)\s*$", tl):
        return dict(kind="bit")
    if re.match(r"boolean\s*$", tl):
        return dict(kind="bool")
    m = re.match(r"(integer|natural|positive)(?:\s+range\s+(.*?)\s+(to|downto)\s+(.*))?\s*$", tl, re.S)
    if m:
        if m.group(2):
            lo, hi = (m.group(2), m.group(4)) if m.group(3) == "to" else (m.group(4), m.group(2))
        else:
            lo, hi = {"integer": ("-2147483648", "2147483647"), "natural": ("0", "2147483647"),
                      "positive": ("1", "2147483647")}[m.group(1)]
        return dict(kind="int", lo=lo.strip(), hi=hi.strip())
    name = re.match(r"(\w+)", tl)
    if name and name.group(1) in types:
        d = dict(types[name.group(1)])
        d["typename"] = name.group(1)
        return d
    return dict(kind="other")


def _vhdl_types(text):
    """type/subtype declarations anywhere in the file (packages included)."""
    types = {}
    for m in re.finditer(r"\btype\s+(\w+)\s+is\s+\(([^;]*?)\)\s*;", text, re.I | re.S):
        lits = [x.strip() for x in m.group(2).split(",")]
        if all(re.match(r"\w+$|'.'$", x) for x in lits):
            types[m.group(1).lower()] = dict(kind="enum", literals=lits)
    for m in re.finditer(r"\btype\s+(\w+)\s+is\s+array\s*\(([^;]*?)\)\s+of\s+([^;]+);", text, re.I | re.S):
        types[m.group(1).lower()] = dict(kind="array")
    for m in re.finditer(r"\bsubtype\s+(\w+)\s+is\s+([^;]+);", text, re.I | re.S):
        types[m.group(1).lower()] = _vhdl_type(m.group(2), types)
    return types


def parse_vhdl(text, path=""):
    text = _strip_vhdl(text)
    types = _vhdl_types(text)
    units = {}
    for m in re.finditer(r"\bentity\s+(\w+)\s+is\b(.*?)\bend\b(?:\s+entity)?(?:\s+\1)?\s*;", text, re.I | re.S):
        u = Unit(m.group(1).lower(), "vhdl", path)
        body = m.group(2)
        g = re.search(r"\bgeneric\s*\(", body, re.I)
        if g:
            inner, _ = _paren_block(body, g.end() - 1)
            for item in _split_top(inner, ";"):
                if ":" in item:
                    names, rest = item.split(":", 1)
                    default = rest.split(":=", 1)[1].strip() if ":=" in rest else None
                    for n in names.split(","):
                        u.generics.append((n.strip().lower(), default))
        p = re.search(r"\bport\s*\(", body, re.I)
        if p:
            inner, _ = _paren_block(body, p.end() - 1)
            for item in _split_top(inner, ";"):
                if ":" not in item:
                    continue
                names, rest = item.split(":", 1)
                md = re.match(r"\s*(in|out|inout|buffer)\s+(.*)$", rest, re.I | re.S)
                if not md:
                    continue
                info = _vhdl_type(md.group(2), types)
                for n in names.split(","):
                    n = n.strip().lower()
                    u.decls[n] = Decl(n, port=md.group(1).lower(), **info)
        units[u.name] = u
    for m in re.finditer(r"\barchitecture\s+\w+\s+of\s+(\w+)\s+is\b(.*?)\bbegin\b", text, re.I | re.S):
        u = units.get(m.group(1).lower())
        if u is None:
            u = units[m.group(1).lower()] = Unit(m.group(1).lower(), "vhdl", path)
        decl_text = m.group(2)
        local = dict(types)
        local.update(_vhdl_types(decl_text))
        for sm in re.finditer(r"\bsignal\s+([\w\s,]+?)\s*:\s*([^;]+);", decl_text, re.I | re.S):
            info = _vhdl_type(sm.group(2), local)
            for n in sm.group(1).split(","):
                n = n.strip().lower()
                u.decls[n] = Decl(n, **info)
    return units


# ------------------------------------------------------------------------ Verilog
def _strip_verilog(text):
    text = re.sub(r"/\*.*?\*/", " ", text, flags=re.S)
    return re.sub(r"//[^\n]*", "", text)


_VDECL = re.compile(r"\b(input|output|inout|wire|reg|logic|integer)\b\s*(?:(?:wire|reg|logic)\s+)?"
                    r"(?:signed\s+)?(\[[^\]]*\])?\s*([^;()]*?)(?=[;)]|,\s*(?:input|output|inout)\b)", re.S)


def parse_verilog(text, path=""):
    text = _strip_verilog(text)
    units = {}
    for m in re.finditer(r"\bmodule\s+(\w+)\s*(#\s*\(.*?\))?\s*(\(.*?\))?\s*;(.*?)\bendmodule\b", text, re.S):
        u = Unit(m.group(1), "verilog", path)
        params = (m.group(2) or "") + m.group(4)
        for pm in re.finditer(r"\bparameter\s+(?:\w+\s+)?(\w+)\s*=\s*([^,;)]+)", params):
            u.generics.append((pm.group(1), pm.group(2).strip()))
        for part in ((m.group(3) or ""), m.group(4)):
            for dm in _VDECL.finditer(part):
                kw, rng, names = dm.group(1), dm.group(2), dm.group(3)
                port = kw if kw in ("input", "output", "inout") else None
                if kw == "integer":
                    info = dict(kind="int", lo="-2147483648", hi="2147483647")
                elif rng:
                    l, r = [x.strip() for x in rng[1:-1].split(":", 1)] if ":" in rng else (rng[1:-1], rng[1:-1])
                    info = dict(kind="vector", left=l, right=r, ascending=None)
                else:
                    info = dict(kind="bit")
                for n in names.split(","):
                    n = re.sub(r"=.*$", "", n).strip()
                    n = re.sub(r"\[.*$", "", n).strip()          # memories: reg [7:0] mem [0:3]
                    if re.match(r"[A-Za-z_]\w*$", n) and n not in ("wire", "reg", "logic", "signed"):
                        old = u.decls.get(n)
                        if old is None or (old.kind == "bit" and info["kind"] != "bit"):
                            u.decls[n] = Decl(n, port=port or (old.port if old else None), **info)
                        elif port and old.port is None:
                            old.port = port
        units[u.name] = u
    return units


def parse_file(path, lang=None):
    try:
        text = open(path, errors="replace").read()
    except OSError:
        return {}
    if lang is None:
        lang = "vhdl" if path.lower().endswith((".vhd", ".vhdl")) else "verilog"
    return parse_vhdl(text, path) if lang == "vhdl" else parse_verilog(text, path)


def eval_int(expr, env):
    """Evaluate a simple integer expression (generics substituted); None if impossible."""
    if expr is None:
        return None
    e = expr.strip().lower()
    e = re.sub(r"\b([a-z_]\w*)\b", lambda m: str(env[m.group(1)]) if m.group(1) in env else m.group(0), e)
    e = re.sub(r"\bmod\b", "%", e)
    e = e.replace("**", "^^")
    if not re.match(r"^[\d\s+\-*/%()^]+$", e):
        return None
    e = e.replace("^^", "**").replace("/", "//")
    try:
        return int(eval(e, {"__builtins__": {}}, {}))   # digits and operators only (checked above)
    except Exception:
        return None
