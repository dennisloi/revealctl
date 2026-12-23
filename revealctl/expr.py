"""Reveal trigger-expression parser (Reveal User Guide, "Trigger Expressions").

    TU1 & TU2 | TU3                 &, |, ^ have equal precedence, left to right
    !TU1 & TU2                      ! binds tighter
    (TU1 & TU2)#2 THEN TU3          a sequence: steps joined by THEN / NEXT
    TU1 ##5 THEN TU2                # = count (any clocks), ## = consecutive count
    TU1 THEN (1)#200                constants 1 / 0
Also accepted: and / or / xor / not (case-insensitive), as the GUI does.

parse(expr, tu_names) -> [Step]; Step.fn(bits) evaluates the combinational part for a
TU-match vector (bit k-1 = TUk), Step.count/.consecutive the counter, Step.link how the
step is entered from the previous one ("THEN", "NEXT", or None for the first).
"""
import re


class ExprError(ValueError):
    pass


class Step:
    def __init__(self, ast, count=1, consecutive=False, link=None, text=""):
        self.ast, self.count, self.consecutive, self.link, self.text = ast, count, consecutive, link, text

    def fn(self, bits):
        return _eval(self.ast, bits)

    def table(self, n_tus):
        """Truth table over all TU combinations: bit i = fn(i)."""
        return sum(1 << i for i in range(1 << n_tus) if self.fn(i))

    def __repr__(self):
        c = "" if self.count == 1 else ("##" if self.consecutive else "#") + str(self.count)
        return f"{self.link + ' ' if self.link else ''}({self.text}){c}"


_TOK = re.compile(r"\s*(##|#|&&|\|\||[&|^!()~]|\d+|[A-Za-z_]\w*)")


def _tokens(s):
    pos, out = 0, []
    s = s.strip()
    while pos < len(s):
        m = _TOK.match(s, pos)
        if not m:
            raise ExprError(f"bad character at {pos}: {s[pos:]!r}")
        out.append(m.group(1))
        pos = m.end()
        while pos < len(s) and s[pos].isspace():
            pos += 1
    return out


_WORD = {"and": "&", "or": "|", "xor": "^", "not": "!", "&&": "&", "||": "|", "~": "!"}


def _eval(a, bits):
    k = a[0]
    if k == "c":
        return a[1]
    if k == "tu":
        return bool(bits >> a[1] & 1)
    if k == "!":
        return not _eval(a[1], bits)
    x, y = _eval(a[1], bits), _eval(a[2], bits)
    return x and y if k == "&" else x or y if k == "|" else x != y


class _P:
    def __init__(self, toks, names):
        self.t, self.i, self.names = toks, 0, names

    def peek(self):
        return self.t[self.i] if self.i < len(self.t) else None

    def take(self):
        v = self.peek()
        self.i += 1
        return v

    def atom(self):
        t = self.take()
        if t is None:
            raise ExprError("unexpected end of expression")
        tl = _WORD.get(t.lower(), t)
        if tl == "!":
            return ("!", self.atom()[0]), False
        if t == "(":
            e = self.comb()
            if self.take() != ")":
                raise ExprError("missing )")
            return e, True
        if t.isdigit():
            if t not in ("0", "1"):
                raise ExprError(f"constant must be 0 or 1, got {t}")
            return ("c", t == "1"), False
        key = t.upper()
        if key in self.names:
            return ("tu", self.names[key]), False
        raise ExprError(f"unknown trigger unit {t!r}")

    def comb(self):
        """Left-to-right chain of & | ^ (equal precedence)."""
        left, paren = self.atom()
        n = 1
        while True:
            t = self.peek()
            op = _WORD.get(t.lower(), t) if t else None
            if op not in ("&", "|", "^"):
                break
            self.take()
            right, _ = self.atom()
            left = (op, left, right)
            n += 1
        self._last_simple = n == 1   # count allowed only on a single TU / parenthesised group
        return left

    def step(self):
        start = self.i
        e = self.comb()
        text = " ".join(self.t[start:self.i])
        count, consec = 1, False
        if self.peek() in ("#", "##"):
            if not self._last_simple:
                raise ExprError("a count (#/##) needs a single trigger unit or parentheses")
            consec = self.take() == "##"
            n = self.take()
            if n is None or not n.isdigit() or int(n) < 1:
                raise ExprError("count must be a positive number")
            count = int(n)
        return Step(e, count, consec, text=text)


def parse(expr, tu_names):
    """tu_names: list of TU names in ID order (TU1 first)."""
    names = {n.upper(): i for i, n in enumerate(tu_names)}
    for i in range(len(tu_names)):          # TUn always works, even if renamed
        names.setdefault(f"TU{i + 1}", i)
    toks = _tokens(expr)
    p = _P(toks, names)
    steps, link = [], None
    while True:
        s = p.step()
        s.link = link
        if link == "NEXT" and s.count > 1 and not s.consecutive:
            raise ExprError("# cannot follow NEXT (use ##)")
        steps.append(s)
        t = p.peek()
        if t is None:
            break
        if t.upper() in ("THEN", "NEXT"):
            link = p.take().upper()
            continue
        raise ExprError(f"unexpected {t!r}")
    return steps
