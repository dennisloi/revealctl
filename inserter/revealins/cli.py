"""revealins - create Reveal Inserter projects (.rvl + .rvs) from Diamond's synthesis output.

  revealins signals IMPL_DIR [PATTERN]        list the probe-able signals (design tree)
  revealins init    IMPL_DIR -o probe.toml    write a starting spec
  revealins make    probe.toml [-o reveal.rvl] check and write reveal.rvl + reveal.rvs
  revealins check   probe.toml [--diamond]    rules only (--diamond: also Diamond's own DRC)
  revealins import  reveal.rvl -o probe.toml  turn an existing Inserter project into a spec
  revealins synth   project.ldf               run Diamond's Synthesize Design without the .rvl
"""
import argparse
import fnmatch
import glob
import os
import shutil
import subprocess
import sys
import tempfile

from . import __version__, design as dsg, drc, rvl, spec as sp


def _load_design(path):
    try:
        return dsg.load(path)
    except FileNotFoundError as e:
        sys.exit(f"revealins: {e}")


def cmd_signals(a):
    d = _load_design(a.impl)
    pat = a.pattern
    print(f"design {d.title}  top {d.top}  {d.family or '?'} {d.device or ''}  {d.entry}")
    if d.clocks:
        print(f"clocks: {', '.join(d.clocks)}")
    rows = []
    for name in sorted(d.signals, key=lambda n: (n.count("/"), n.lower())):
        s = d.signals[name]
        if pat and not fnmatch.fnmatchcase(name.lower(), pat.lower()):
            continue
        rows.append(s.describe())
    w = max([len(r[0]) for r in rows] + [10])
    for n, width, extra in rows:
        print(f"  {n:<{w}} {width:4}  {extra}")
    print(f"{len(rows)} signals" + (" (rtl-only = merged into another net by synthesis, still probe-able)"
                                    if any("rtl-only" in r[2] for r in rows) else ""))
    for wmsg in d.warnings:
        print("note:", wmsg)
    if d.has_core:
        print("WARNING: this netlist was synthesized WITH a Reveal core: istflow rewrites the hierarchy and\n"
              "         renames the probed nets, so the list is incomplete. Run 'revealins synth <project>.ldf'.")


def cmd_init(a):
    d = _load_design(a.impl)
    clk = d.clocks[0] if d.clocks else next((n for n, s in d.signals.items() if s.port == "in" and "clk" in n.lower()), "clk")
    cands = [s for s in d.signals.values() if s.source == "netlist" and s.name != clk and s.kind in ("bit", "vector", "bool")
             and s.port is None]
    first = sorted(cands, key=lambda s: (not s.is_reg, s.name.count("/"), s.name))[:4]
    impl = os.path.relpath(os.path.abspath(a.impl), os.path.dirname(os.path.abspath(a.output)))
    if impl.count("..") > 2:
        impl = os.path.abspath(a.impl)
    lines = [f"# revealins probe spec for design '{d.title}' (top {d.top}).",
             "# Edit, then:  revealins make " + os.path.basename(a.output),
             f'netlist = "{impl}"', "",
             "[core]",
             f'# name = "{d.top}_LA0"',
             f'clock = "{clk}"',
             "depth = 1024                 # 16 .. 65536 samples",
             '# memory = "EBR"             # trace buffer in EBR or DRAM (distributed RAM)',
             "# timestamp = 0              # timestamp bits (0 = off)",
             "# include_trigger = false    # add the trigger signals to the trace",
             '# capture = "single"         # single | multiple (segmented)',
             "# min_samples = 8            # multiple: minimum samples per trigger",
             '# sample_enable = "en"       # "!en" = active low',
             "# final_counter = 0          # final event counter max (0 = off)",
             '# radix = "bin"              # default TU radix: bin oct dec hex',
             '# trigger_out = { net = "trig_out", type = "NET", active_low = false, min_pulse = 0 }',
             '# por = { enable = "por_en", active_low = false, triggers = 1 }',
             "trace = ["]
    lines += [f'    "{s.name}",' for s in first]
    lines += ["]", "",
              "[[tu]]",
              f'signals = ["{first[0].name if first else ""}"]',
              'op = "=="                   # == != > >= < <= rise fall serial',
              f'value = "0b{"0" * (first[0].width if first else 1)}"' + "      # 0x.. 0b.. 0o.. decimal; x = don't care",
              "", "[[te]]",
              'expr = "TU1"                # & | ^ ! () THEN NEXT #n ##n',
              "# max_sequence = 1          # derived from the expression when omitted",
              "# max_count = 1",
              '# memory = "EBR"            # EBR | slice', "",
              "# ---- signals in the synthesized design (name[range] width notes) ----"]
    for name in sorted(d.signals, key=lambda n: (n.count("/"), n.lower())):
        n, w, extra = d.signals[name].describe()
        lines.append(f"# {n:<40} {w:4}  {extra}")
    if os.path.exists(a.output) and not a.force:
        sys.exit(f"revealins: {a.output} exists (use --force)")
    with open(a.output, "w") as f:
        f.write("\n".join(lines) + "\n")
    print(f"wrote {a.output}: {len(d.signals)} signals listed; clock '{clk}'")


def _build(a):
    spec = sp.read(a.spec)
    impl = a.netlist or sp.netlist_path(spec, a.spec)
    if not impl:
        sys.exit("revealins: no netlist: set 'netlist = \"impl1\"' in the spec or use --netlist")
    d = _load_design(impl)
    core = sp.build(d, spec)
    problems = drc.check(d, core)
    return d, core, problems, spec


def _report(problems, verbose):
    errors = [m for s, m in problems if s == "error"]
    for s, m in problems:
        if s == "info" and not verbose:
            continue
        print(f"{s.upper():7} {m}")
    print("Design Rule Check " + ("FAILED" if errors else "PASSED") + (f": {len(errors)} error(s)" if errors else ""))
    return not errors


def cmd_make(a):
    d, core, problems, spec = _build(a)
    ok = _report(problems, a.verbose)
    if not ok and not a.force:
        return 1
    out = a.output or spec.get("output") or os.path.join(os.path.dirname(os.path.abspath(a.spec)), "reveal.rvl")
    if not os.path.isabs(out) and not a.output:
        out = os.path.join(os.path.dirname(os.path.abspath(a.spec)), out)
    import re as _re
    if not _re.match(r"[A-Za-z0-9_.]+$", os.path.basename(out)):
        print(f"WARNING file name '{os.path.basename(out)}': the Inserter refuses names with other characters "
              "than letters, digits and '_' (\"Invalid file name\") when it saves")
    rvl_path, rvs_path = rvl.write(d, core, out)
    print(f"wrote {rvl_path}\n      {rvs_path}")
    print(f"core {core.name}: {drc.trace_width(core)} trace bits, {len(core.tus)} TU, {len(core.tes)} TE, "
          f"depth {core.depth}, Reveal_sig {core.signature}")
    print("next: add the .rvl to the Diamond project (Tcl: prj_src add " + os.path.basename(rvl_path)
          + ") and run the flow; istflow inserts the core during synthesis")
    if a.diamond:
        return 0 if diamond_drc(d, rvl_path, a.ldf) else 1
    return 0


def cmd_check(a):
    d, core, problems, _ = _build(a)
    ok = _report(problems, a.verbose)
    if a.diamond and ok:
        with tempfile.TemporaryDirectory() as tmp:
            p = os.path.join(tmp, "check.rvl")
            rvl.write(d, core, p)
            ok = diamond_drc(d, p, a.ldf)
    return 0 if ok else 1


def find_diamondc():
    cands = [os.environ.get("DIAMONDC", "")]
    for base in filter(None, [os.environ.get("DIAMOND_DIR"), os.environ.get("FOUNDRY", "").rsplit("/ispfpga", 1)[0]]):
        cands.append(os.path.join(base, "bin", "lin64", "diamondc"))
    cands += sorted(glob.glob("/usr/local/diamond/*/bin/lin64/diamondc") + glob.glob("/opt/lscc/diamond/*/bin/lin64/diamondc"),
                    reverse=True)
    cands.append(shutil.which("diamondc") or "")
    return next((c for c in cands if c and os.path.exists(c)), None)


def find_ldf(d, ldf=None):
    if ldf:
        return ldf
    impl = os.path.dirname(os.path.abspath(d.files["lsedata"]))
    for cand in (os.path.join(os.path.dirname(impl), f"{d.title}.ldf"),):
        if os.path.exists(cand):
            return cand
    found = glob.glob(os.path.join(os.path.dirname(impl), "*.ldf"))
    return found[0] if len(found) == 1 else None


def diamond_drc(d, rvl_path, ldf=None):
    """Optional cross-check: run Diamond's Inserter DRC (rvl_project run -drc) on the files."""
    dc = find_diamondc()
    ldf = find_ldf(d, ldf)
    if not dc or not ldf:
        print("diamond DRC: skipped (" + ("diamondc not found; set DIAMONDC" if not dc else "no .ldf found; use --ldf") + ")")
        return True
    with tempfile.TemporaryDirectory() as tmp:
        tcl = os.path.join(tmp, "drc.tcl")
        with open(tcl, "w") as f:
            f.write(f'prj_project open "{os.path.abspath(ldf)}"\nrvl_project open "{os.path.abspath(rvl_path)}"\n'
                    'if {[catch {rvl_project run -drc} e]} { puts "REVEALINS_DRC_FAILED" }\n'
                    "rvl_project close -force\nprj_project close\n")
        r = subprocess.run([dc, tcl], cwd=os.path.dirname(os.path.abspath(ldf)), stdout=subprocess.PIPE,
                           stderr=subprocess.STDOUT, text=True, timeout=600)
    text = r.stdout.split("Loading Reveal project...", 1)[-1]
    lines = [l.strip() for l in text.splitlines() if l.strip().startswith(("ERROR", "WARNING", "INFO - The number", "Design Rule"))]
    for l in lines:
        print("diamond:", l)
    ok = "REVEALINS_DRC_FAILED" not in text and any("Design Rule Check PASSED" in l for l in lines)
    print("diamond DRC: " + ("PASSED" if ok else "FAILED"))
    return ok


def cmd_synth(a):
    """Synthesis without the Reveal core: the netlist revealins reads must not contain one
    (istflow rewrites the hierarchy and renames the probed nets)."""
    import xml.etree.ElementTree as ET
    dc = find_diamondc()
    if not dc:
        sys.exit("revealins: diamondc not found (set DIAMONDC)")
    ldf = os.path.abspath(a.ldf)
    root = ET.parse(ldf).getroot()
    impl = a.impl or root.get("default_implementation")
    el = next((i for i in root.iter("Implementation") if i.get("title") == impl), None)
    if el is None:
        sys.exit(f"revealins: no implementation '{impl}' in {ldf}")
    rvls = [s.get("name") for s in el.iter("Source") if s.get("type") == "Reveal" and not s.get("excluded")]
    with tempfile.TemporaryDirectory() as tmp:
        tcl = os.path.join(tmp, "synth.tcl")
        with open(tcl, "w") as f:
            f.write(f'prj_project open "{ldf}"\n')
            for r in rvls:
                f.write(f'prj_src exclude -impl {impl} "{r}"\n')
            f.write(f"prj_run Synthesis -impl {impl}\nprj_project close\n")
        before = open(ldf, "rb").read()
        print(f"synthesizing {os.path.basename(ldf)} / {impl}" + (f" without {', '.join(rvls)}" if rvls else ""))
        r = subprocess.run([dc, tcl], cwd=os.path.dirname(ldf), stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                           text=True)
        if open(ldf, "rb").read() != before:
            with open(ldf, "wb") as f:          # never leave the .rvl excluded
                f.write(before)
    errs = [l for l in r.stdout.splitlines() if l.startswith("ERROR")]
    for l in errs[:10]:
        print(l)
    impl_dir = os.path.join(os.path.dirname(ldf), el.get("dir") or impl)
    if r.returncode or errs:
        print("synthesis FAILED")
        return 1
    d = _load_design(impl_dir)
    print(f"ok: {impl_dir}: {len(d.signals)} signals" + ("" if not d.has_core else " (still contains a core?)"))
    return 0


def cmd_import(a):
    s = rvl.read(a.rvl, a.rvs)
    text = rvl.to_toml(s, a.netlist)
    if a.output:
        with open(a.output, "w") as f:
            f.write(text)
        print(f"wrote {a.output}")
    else:
        print(text)


def main(argv=None):
    ap = argparse.ArgumentParser(prog="revealins", description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--version", action="version", version=f"revealins {__version__}")
    sub = ap.add_subparsers(dest="cmd", required=True)
    p = sub.add_parser("signals", help="list probe-able signals")
    p.add_argument("impl", help="implementation directory after synthesis (or its .lsedata)")
    p.add_argument("pattern", nargs="?", help="glob filter, e.g. 'u_cnt/*'")
    p.set_defaults(fn=cmd_signals)
    p = sub.add_parser("init", help="write a starting spec")
    p.add_argument("impl")
    p.add_argument("-o", "--output", default="probe.toml")
    p.add_argument("--force", action="store_true")
    p.set_defaults(fn=cmd_init)
    for name, fn in (("make", cmd_make), ("check", cmd_check)):
        p = sub.add_parser(name, help="write .rvl/.rvs" if name == "make" else "design rules only")
        p.add_argument("spec")
        p.add_argument("--netlist", help="override the spec's netlist (implementation dir)")
        p.add_argument("--diamond", action="store_true", help="also run Diamond's Inserter DRC (needs Diamond)")
        p.add_argument("--ldf", help="Diamond project for --diamond (default: next to the impl dir)")
        p.add_argument("-v", "--verbose", action="store_true")
        if name == "make":
            p.add_argument("-o", "--output", help="output .rvl (the .rvs is written next to it)")
            p.add_argument("--force", action="store_true", help="write even if the rules fail")
        p.set_defaults(fn=fn)
    p = sub.add_parser("synth", help="Diamond synthesis without the Reveal core (needs Diamond)")
    p.add_argument("ldf")
    p.add_argument("--impl", help="implementation (default: the project's default)")
    p.set_defaults(fn=cmd_synth)
    p = sub.add_parser("import", help="existing .rvl/.rvs -> spec")
    p.add_argument("rvl")
    p.add_argument("--rvs")
    p.add_argument("--netlist", help="netlist path to put in the spec")
    p.add_argument("-o", "--output")
    p.set_defaults(fn=cmd_import)
    a = ap.parse_args(argv)
    return a.fn(a) or 0


if __name__ == "__main__":
    sys.exit(main())
