"""revealctl-selftest - check an installation without hardware.

    revealctl-selftest [SESSIONS_DIR]

Checks the Rust module, libusb, the FTDI cable (optional) and Tk. With SESSIONS_DIR it also
replays the recorded Diamond sessions in it, one folder each with trace.log, reveal.rvl,
reveal.rvs, out.vcd (Diamond's export) and args.txt (revealctl arguments): every JTAG scan
must equal the recording, and the samples must equal Diamond's VCD.
"""
import argparse
import contextlib
import io
import os
import re
import sys
import tempfile

from . import cli


def _read_vcd(path):
    """Per-sample {signal: value}, one sample per '#time' block (Diamond: bit-wise wires;
    revealctl: buses plus a closing end-time block)."""
    ids, cur, rows, started, ours = {}, {}, [], False, False
    for line in open(path):
        line = line.strip()
        if line.startswith("$comment revealctl"):
            ours = True
        m = re.match(r"\$var \w+ (\d+) (\S+) (\S+?)(?:\[(\d+)\])? \$end", line)
        if m:
            ids[m.group(2)] = (m.group(3), int(m.group(4)) if m.group(4) else None)
            continue
        if line.startswith("#"):
            if started:
                rows.append(dict(cur))
            started = True
            continue
        m = re.match(r"b([01]+) (\S+)$", line) or re.match(r"([01])(\S+)$", line)
        if m and m.group(2) in ids:
            name, bit = ids[m.group(2)]
            v = int(m.group(1), 2)
            if bit is None:
                cur[name] = v
            else:
                cur[name] = (cur.get(name, 0) & ~(1 << bit)) | (v << bit)
    if started and not ours:
        rows.append(dict(cur))
    return rows


def run_session(d):
    args = open(os.path.join(d, "args.txt")).read().split()
    args = [os.path.join(d, a) if a in ("reveal.rvl", "reveal.rvs") else a for a in args]
    with tempfile.TemporaryDirectory() as tmp:
        out = os.path.join(tmp, "r.vcd")
        buf = io.StringIO()
        with contextlib.redirect_stdout(buf), contextlib.redirect_stderr(buf):
            rc = cli.main(["--replay", os.path.join(d, "trace.log")] + args + ["-o", out])
        if rc:
            return False, f"rc={rc}: {buf.getvalue().strip().splitlines()[-1:]}"
        m = re.search(r"replay: (\d+) JTAG operations matched", buf.getvalue())
        mine, ref = _read_vcd(out), _read_vcd(os.path.join(d, "out.vcd"))
        if len(mine) != len(ref):
            return False, f"{len(mine)} samples, Diamond {len(ref)}"
        for i, (a, b) in enumerate(zip(mine, ref)):
            for k, v in b.items():
                if k in a and a[k] != v:
                    return False, f"sample {i}: {k}={a[k]:x}, Diamond {v:x}"
        return True, f"{m.group(1)} JTAG operations and {len(ref)} samples identical to Diamond"


def main(argv=None):
    ap = argparse.ArgumentParser(prog="revealctl-selftest", description=__doc__,
                                 formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("sessions", nargs="?", metavar="SESSIONS_DIR", help="recorded Diamond sessions to replay")
    data = ap.parse_args(argv).sessions
    names = sorted(n for n in os.listdir(data) if os.path.isdir(os.path.join(data, n))) if data else []
    if data and not names:
        print(f"no sessions in {data}")
        return 1
    ok_all = True
    if names:
        print("replaying recorded Diamond sessions:")
    for name in names:
        ok, msg = run_session(os.path.join(data, name))
        ok_all &= ok
        print(f"  {'PASS' if ok else 'FAIL'} {name:14} {msg}")
    print("\nRust library (revealctl_rs, used by the GUI):")
    try:
        import revealctl_rs as rs
        print(f"  ok   revealctl_rs {rs.__version__}")
        for name in names:
            d = os.path.join(data, name)
            args = open(os.path.join(d, "args.txt")).read().split()
            pos = args[args.index("--pos") + 1] if "--pos" in args else None
            cap = rs.Analyzer(replay=os.path.join(d, "trace.log")).capture(
                os.path.join(d, "reveal.rvl"), dict(rvs=os.path.join(d, "reveal.rvs"), pos=pos))
            with tempfile.TemporaryDirectory() as tmp:
                out = os.path.join(tmp, "r.vcd")
                cap.write_vcd(out)
                mine, ref = _read_vcd(out), _read_vcd(os.path.join(d, "out.vcd"))
            ok = cap.replay[1] == 0 and len(mine) == len(ref) and all(
                a.get(k, v) == v for a, b in zip(mine, ref) for k, v in b.items())
            ok_all &= ok
            print(f"  {'PASS' if ok else 'FAIL'} {name:14} {cap.replay[0]} JTAG operations, {len(mine)} samples")
    except ImportError as e:
        print(f"  note revealctl_rs not installed ({e}): revealctl-gui will not start")
    print("\nchecking the USB side:")
    try:
        import usb.core
        import usb.backend.libusb1 as lb
        if lb.get_backend() is None:
            print("  FAIL libusb-1.0 not found (install libusb1 / libusb-1.0-0)")
            ok_all = False
        else:
            print("  ok   libusb-1.0 found")
            devs = list(usb.core.find(find_all=True, idVendor=0x0403))
            print(f"  {'ok  ' if devs else 'note'} {len(devs)} FTDI device(s) on the bus"
                  + ("" if devs else " (plug in the JTAG cable to use it)"))
    except Exception as e:
        print(f"  FAIL pyusb: {e}")
        ok_all = False
    try:
        import tkinter  # noqa: F401
        print("  ok   tkinter available (revealctl-gui)")
    except ImportError:
        print("  note tkinter missing: revealctl-gui will not start (install python3-tkinter / python3-tk)")
    print("\nSELFTEST " + ("PASSED" if ok_all else "FAILED"))
    return 0 if ok_all else 1


if __name__ == "__main__":
    sys.exit(main())
