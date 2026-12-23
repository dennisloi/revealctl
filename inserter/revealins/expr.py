"""Trigger-expression syntax check (Reveal User Guide, "Trigger Expressions").

    TU1 & TU2 | TU3          & | ^ equal precedence, left to right; ! binds tighter
    (TU1 & TU2)#2 THEN TU3   steps joined by THEN / NEXT, one #n / ##n count per step,
    TU1 THEN (1)#200         only after a single TU or a parenthesised group; constants 0/1
    TU1 NEXT TU2 ##2         '#' is not allowed in a step entered with NEXT ('##' is)

check(expr, tu_names) -> (steps, max_count, used TU names); raises ExprError.
"""
import re


class ExprError(ValueError):
    pass


_TOK = re.compile(r"\s*(##|#|&&|\|\||[&|^!~()]|\d+|[A-Za-z_]\w*)")
_WORD = {"and": "&", "or": "|", "xor": "^", "not": "!", "&&": "&", "||": "|", "~": "!"}


def _tokens(s):
    out, pos = [], 0
    s = s.rstrip()
    while pos < len(s):
        m = _TOK.match(s, pos)
        if not m or not m.group(1):
            raise ExprError(f"unexpected character at position {pos}: {s[pos:]!r}")
        out.append((m.group(1), m.start(1)))
        pos = m.end()
    return out


def check(expr, tu_names):
    if not expr or not expr.strip():
        raise ExprError("empty expression")
    names = {n.upper(): n for n in tu_names}
    toks = _tokens(expr)
    i, used = 0, []

    def peek():
        return toks[i][0] if i < len(toks) else None

    def take():
        nonlocal i
        if i >= len(toks):
            raise ExprError(f"unexpected end after {expr.strip()!r}")
        i += 1
        return toks[i - 1][0]

    def atom():
        t = take()
        w = _WORD.get(t.lower(), t)
        if w == "!":
            atom()
            return False
        if t == "(":
            comb()
            if take() != ")":
                raise ExprError("missing ')'")
            return True
        if t.isdigit():
            if t not in ("0", "1"):
                raise ExprError(f"constant must be 0 or 1, not {t}")
            return False
        if t.upper() in names:
            used.append(names[t.upper()])
            return True
        if re.match(r"[A-Za-z_]\w*$", t):
            raise ExprError(f"'{t}' is not a valid trigger unit name")
        raise ExprError(f"unexpected '{t}'")

    def comb():
        single = atom()
        n = 1
        while peek() is not None and _WORD.get(peek().lower(), peek()) in ("&", "|", "^"):
            take()
            atom()
            n += 1
        return single and n == 1

    steps, max_count, link = 0, 1, None
    while True:
        countable = comb()
        if peek() in ("#", "##"):
            op = take()
            if not countable:
                raise ExprError("a count (#/##) needs a single trigger unit or a parenthesised group")
            n = take()
            if not n.isdigit() or int(n) < 1:
                raise ExprError("count must be a positive number")
            if link == "NEXT" and op == "#":
                raise ExprError("'#' cannot be used in a step entered with NEXT (use '##')")
            max_count = max(max_count, int(n))
        steps += 1
        t = peek()
        if t is None:
            break
        if t.upper() in ("THEN", "NEXT"):
            link = take().upper()
            continue
        if t in ("#", "##"):
            raise ExprError("only one count (#/##) per sequence step")
        raise ExprError(f"unexpected '{t}'")
    return steps, max_count, used
