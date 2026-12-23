"""revealctl - open-source host for Lattice Reveal logic-analyzer cores (ECP5).

    revealctl info    --rvl reveal.rvl
    revealctl capture --rvl reveal.rvl [--rvs reveal.rvs] [trigger options] [-o out.vcd]
    revealctl por     --rvl reveal.rvl [-o out.vcd]       data a POR core captured at power-up

Trigger options (everything the Analyzer's LA Trigger tab offers):
    --tu TU1=0x12xx        TU value (0x.., 0b.., 0o.., decimal; x = don't care)
    --op TU2=">="          ==  !=  >  >=  <  <=  rise  fall   (serial compare is fixed in the .rvl)
    --te "TU1 THEN TU2#3"  TE1 expression; --te TE2="..." for others; listed TEs are enabled
    --te-off TE1           disable a TE;   --and-all  combine enabled TEs with AND (default OR)
    --final-count N        final event counter (core built with it)
    --samples N --triggers N   multiple-trigger capture
    --pos pre|center|post|N    samples before the trigger (per trigger)
    --manual [SECONDS]     manual trigger(s), every SECONDS (default: at once, then every 0.5 s)
Ctrl-C while waiting stops the core and reads whatever triggers were captured.
Add --replay trace.log to run offline against a recorded Diamond session.
"""
import argparse
import sys

from . import config, expr, vcd
from .jtag import JtagError, MpsseJtag, ReplayJtag, ReplayMismatch
from .protocol import MIN_POST, TRIG_PIPELINE, ProtocolError, RevealCore, unroll


def open_jtag(a):
    if a.replay:
        return ReplayJtag(a.replay)
    return MpsseJtag(a.url, frequency=a.freq_mhz * 1e6)


def connect(a, core, j, log):
    rc = RevealCore(j, log=log)
    sig, por_status = rc.connect(por=core.por)
    ok = sig == core.signature
    print(f"core {core.name}: signature chip=0x{sig:08x} rvl=0x{core.signature:08x} "
          f"{'OK' if ok else 'MISMATCH'}")
    if not ok and not a.force:
        raise ProtocolError("bitstream and .rvl do not match (use --force to ignore)")
    return rc, por_status


def cmd_info(a, j, log):
    core = config.load_rvl(a.rvl, a.core)
    _, por_status = connect(a, core, j, log)
    mode = f"multiple trigger (min {core.min_samples} samples/trigger)" if core.capture_mode else "single trigger"
    print(f"  depth {core.depth}, {mode}, sample width {core.sample_width} bits "
          f"(trace {core.width}, trigger signals {core.trig_width}, timestamp {core.timestamp})")
    opts = [n for n, on in (("sample enable", core.sample_enable), ("POR", core.por)) if on]
    if core.event_cnt:
        opts.append(f"final event counter <= {core.event_cnt}")
    if opts:
        print("  options: " + ", ".join(opts))
    if por_status is not None:
        print(f"  POR capture {'complete' if por_status == 5 else 'armed, waiting for trigger'}")
    for s in core.trace:
        print(f"  trace  {s.name:20} {len(s.bits):3} bit(s)")
    for t in core.tus:
        kind = f"serial compare, {t.serial} bits" if t.serial else f"{t.width} bit(s)"
        print(f"  {t.name:6} {t.signals:20} {kind}")
    for t in core.tes:
        print(f"  {t.name:6} max sequence {t.max_seq}, max event count {t.max_cnt}, "
              f"{'EBR' if t.resource else 'slices'}")


# ----------------------------------------------------------------------------
def setup_trigger(a, core):
    s = config.load_rvs(a.rvs, core) if a.rvs else config.Settings()
    by_name = {}
    for t in core.tus:
        by_name[t.name.upper()] = t
        by_name[f"TU{t.id}"] = t
    for spec in a.op or []:
        name, op = spec.split("=", 1)
        t = by_name[name.strip().upper()]
        if op.strip().lower() not in config.OPERATORS:
            raise ValueError(f"unknown operator '{op}' (known: {', '.join(sorted(set(config.OP_NAMES.values())))})")
        config.apply_tu(t, op=config.OPERATORS[op.strip().lower()])
    for spec in a.tu or []:
        name, val = spec.split("=", 1)
        t = by_name.get(name.strip().upper())
        if t is None:
            raise ValueError(f"no trigger unit {name}")
        config.apply_tu(t, value=val)
    for t in core.tus:      # edge operator without bits selected: watch every bit (GUI default)
        if t.op in config.EDGE_OPS and not t.value:
            t.value = (1 << t.width) - 1
    te_by = {}
    for t in core.tes:
        te_by[t.name.upper()] = t
        te_by[f"TE{t.id}"] = t
    for spec in a.te or []:
        head, _, rest = spec.partition("=")
        if rest and head.strip().upper() in te_by:
            t, e = te_by[head.strip().upper()], rest
        else:
            t, e = core.tes[0], spec
        t.expr, t.enable = e.strip(), True
    for name in a.te_off or []:
        te_by[name.strip().upper()].enable = False
    if not any(t.enable and t.expr for t in core.tes):
        core.tes[0].expr, core.tes[0].enable = "TU1", True
    if a.and_all:
        s.and_all = True
    if a.or_all:
        s.and_all = False
    if a.final_count is not None:
        s.final_count = a.final_count
    if a.samples:
        s.samples = a.samples
    if a.triggers:
        s.triggers = a.triggers
    if a.pos is not None:
        s.position = int(a.pos) if a.pos.isdigit() else a.pos.lower()

    names = [t.name for t in core.tus]
    steps = []
    for t in core.tes:
        if not (t.enable and t.expr):
            steps.append([])
            continue
        st = expr.parse(t.expr, names)
        if len(st) > t.max_seq:
            raise ValueError(f"{t.name}: sequence depth {len(st)} > max sequence depth {t.max_seq} (Inserter)")
        for x in st:
            if x.count > max(1, t.max_cnt):
                raise ValueError(f"{t.name}: count {x.count} > max event counter {t.max_cnt} (Inserter)")
        steps.append(st)
    if s.final_count and not core.event_cnt:
        raise ValueError("core was built without the final event counter")
    if s.final_count > core.event_cnt:
        raise ValueError(f"final event count {s.final_count} > maximum {core.event_cnt}")

    S = s.samples or core.depth
    if not core.capture_mode:
        if S != core.depth or s.triggers != 1:
            raise ValueError("core is built for single trigger capture (no --samples/--triggers)")
    else:
        if S & (S - 1) or not core.min_samples <= S <= core.depth:
            raise ValueError(f"--samples must be a power of 2 in {core.min_samples}..{core.depth}")
        if s.triggers < 1 or S * s.triggers > core.depth:
            raise ValueError(f"--triggers x --samples must not exceed the buffer depth {core.depth}")
    s.samples = S
    max_pos = S - 1 - TRIG_PIPELINE - MIN_POST
    p = s.position
    pos = {"pre": S // 16, "center": S // 2, "post": min(S - S // 16, max_pos)}.get(p, p)
    if not isinstance(pos, int) or not 0 <= pos <= max_pos:
        raise ValueError(f"--pos must be pre, center, post or 0..{max_pos}")
    return s, steps, pos


def decode(core, segs_samples, use_ts):
    """-> (signal list [(name, width)], rows) for the exporters."""
    sigs = [(s.name, len(s.bits)) for s in core.trace]
    fields = [("trace", s) for s in core.trace]
    off = core.width
    if core.inc_trig:
        for name, w in core.trig_signals:
            sigs.append((f"trig_{name}", w))
            fields.append(("slice", (off, w)))
            off += w
    if core.timestamp:
        sigs.append(("reveal_timestamp", core.timestamp))
        fields.append(("slice", (off, core.timestamp)))
    rows, t, prev_ts = [], 0, None
    for k, (seg, pos) in enumerate(segs_samples):
        for i, smp in enumerate(seg):
            vals = []
            for kind, f in fields:
                if kind == "trace":
                    vals.append(sum(((smp >> b) & 1) << n for n, b in enumerate(f.bits)))
                else:
                    vals.append((smp >> f[0]) & ((1 << f[1]) - 1))
            if use_ts and core.timestamp and rows:
                t = rows[-1]["t"] + (((vals[-1] - prev_ts) % (1 << core.timestamp)) or 1)
            elif rows:
                t = rows[-1]["t"] + 1
            prev_ts = vals[-1] if core.timestamp else None
            rows.append(dict(t=t, seg=k, trig=i == pos, v=vals))
    return sigs, rows


def cmd_capture(a, j, log):
    core = config.load_rvl(a.rvl, a.core)
    s, steps, pos = setup_trigger(a, core)
    pre = pos + TRIG_PIPELINE
    post = s.samples - 1 - pre
    for t, st in zip(core.tes, steps):
        if st:
            print(f"{t.name}: {t.expr}  -> {' '.join(map(repr, st))}")
    for t in core.tus:
        print(f"  {t.name} {t.signals}: {config.OP_NAMES[t.op]} value=0x{t.value:x} mask=0x{t.mask:x}")
    if core.capture_mode:
        print(f"capture: {s.triggers} trigger(s) x {s.samples} samples, trigger at {pos}"
              f"{', AND all TEs' if s.and_all else ''}{f', final count {s.final_count}' if s.final_count else ''}")
    else:
        print(f"capture: {s.samples} samples, trigger at {pos}"
              f"{', AND all TEs' if s.and_all else ''}{f', final count {s.final_count}' if s.final_count else ''}")

    rc, por_status = connect(a, core, j, log)
    if por_status is not None:
        print("note: POR capture pending in the core - it is replaced by this run (use `por` to read it)")
    rc.configure(core, steps, s, pre, post)
    rc.arm()
    return finish(a, j, rc, core, s, pos)


def cmd_por(a, j, log):
    core = config.load_rvl(a.rvl, a.core)
    if not core.por:
        raise ValueError("core was built without POR debug")
    rc, por_status = connect(a, core, j, log)
    if por_status is None:
        print("no POR capture in the core (already read, or the core was re-armed)")
        return 2
    s = config.Settings(samples=core.depth if not core.capture_mode else (a.samples or core.min_samples),
                        triggers=a.triggers or 1)
    rc.arm()                         # Diamond re-issues ARM; the POR trigger setup stays
    return finish(a, j, rc, core, s, None)


def finish(a, j, rc, core, s, pos):
    print("armed, waiting for trigger" + ("" if a.timeout is None else f" (timeout {a.timeout}s)")
          + " ... (Ctrl-C = stop)")
    interval = 0 if a.replay else 0.5
    stop = {"flag": False}
    try:
        segs = core.depth // s.samples
        how = rc.wait(triggers=s.triggers, segments=segs, timeout=a.timeout, interval=interval,
                      manual_at=a.manual, stop_flag=lambda: stop["flag"])
    except KeyboardInterrupt:
        stop["flag"] = True
        how = rc.wait(triggers=s.triggers, segments=core.depth // s.samples, timeout=0, interval=0,
                      stop_flag=lambda: True)
    if how in ("timeout", "aborted"):
        if how == "timeout":
            rc.stop()
        print("no trigger" + (" (timeout)" if how == "timeout" else " (stopped)"))
        return 2
    raw, pre, segs = rc.readout(core, core.sample_width, s.samples, s.triggers,
                                how="done" if how == "done" else "stop")
    pos = pre - TRIG_PIPELINE
    seg_samples = unroll(raw, s.samples, pre, s.samples - 1 - pre, segs)
    short = [k for k, (smp, _) in enumerate(seg_samples) if len(smp) < s.samples]
    note = f"{len(segs)} trigger(s) x {s.samples} samples, trigger at {pos}"
    if short:
        note += (f"; trigger(s) {short} fired before the pre-trigger buffer was filled: "
                 f"only {', '.join(str(len(seg_samples[k][0])) for k in short)} valid samples")
    if core.sample_enable:
        note += "; sample enable: trigger point is approximate (+-5 samples)"
    sigs, rows = decode(core, seg_samples, a.timestamp_time)
    out = a.out or "capture.vcd"
    vcd.write(out, sigs, rows, a.clk_mhz, note=f"core {core.name}: {note}")
    if a.txt:
        vcd.write_txt(a.txt, sigs, rows)
    print(f"captured {note} -> {out}")
    if isinstance(j, ReplayJtag):
        print(f"replay: {j.checked} JTAG operations matched the recording, {j.remaining()} left over")
    return 0


def main(argv=None):
    ap = argparse.ArgumentParser(prog="revealctl", description=__doc__,
                                 formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--url", default="ftdi://0x0403:0x6010/1", help="pyftdi URL of the JTAG cable")
    ap.add_argument("--freq-mhz", type=float, default=15.0, help="TCK frequency (Diamond uses 15)")
    ap.add_argument("--replay", metavar="TRACE", help="offline: replay a recorded session (trace.log)")
    ap.add_argument("-v", "--verbose", action="store_true", help="log every register access")
    sub = ap.add_subparsers(dest="cmd", required=True)
    for name in ("info", "capture", "por"):
        p = sub.add_parser(name)
        p.add_argument("--rvl", required=True)
        p.add_argument("--core", type=int, default=0)
        p.add_argument("--force", action="store_true", help="ignore signature mismatch")
        if name == "info":
            continue
        if name == "capture":
            p.add_argument("--rvs", help="take TU/TE settings and trigger options from a .rvs")
            p.add_argument("--tu", action="append", metavar="TUn=VALUE", help="e.g. TU1=0x12xx")
            p.add_argument("--op", action="append", metavar="TUn=OP", help="== != > >= < <= rise fall")
            p.add_argument("--te", action="append", metavar="[TEn=]EXPR", help='e.g. "TU1 THEN TU2 #3"')
            p.add_argument("--te-off", action="append", metavar="TEn")
            g = p.add_mutually_exclusive_group()
            g.add_argument("--and-all", action="store_true")
            g.add_argument("--or-all", action="store_true")
            p.add_argument("--final-count", type=int)
            p.add_argument("--pos", help="pre | center | post | samples before the trigger")
            p.add_argument("--manual", type=float, nargs="?", const=0.0, metavar="SECONDS",
                           help="manual trigger after SECONDS, repeated every SECONDS (min 0.5) until the capture is complete")
        p.add_argument("--samples", type=int, help="samples per trigger (multiple trigger capture)")
        p.add_argument("--triggers", type=int, help="number of triggers (multiple trigger capture)")
        p.add_argument("--timeout", type=float, help="seconds to wait for the trigger")
        p.add_argument("--clk-mhz", type=float, default=50.0, help="sample clock, for VCD timing")
        p.add_argument("--timestamp-time", action="store_true",
                       help="use the core's timestamp as VCD time (gaps from sample enable)")
        p.add_argument("-o", "--out")
        p.add_argument("--txt", help="also write a text table")
    a = ap.parse_args(argv)
    if a.cmd == "por":
        a.manual = None
    log = (lambda m: print("   ", m)) if a.verbose else None
    j = None
    try:
        j = open_jtag(a)
        return {"info": cmd_info, "capture": cmd_capture, "por": cmd_por}[a.cmd](a, j, log) or 0
    except ReplayMismatch as e:
        print(f"REPLAY MISMATCH {e}", file=sys.stderr)
        return 3
    except (JtagError, ProtocolError, ValueError, expr.ExprError) as e:
        print(f"error: {e}", file=sys.stderr)
        return 1
    finally:
        if j:
            j.close()


if __name__ == "__main__":
    sys.exit(main())
