"""Waveform export: VCD and text (like Reveal Analyzer's export -vcd / -txt).

`rows` are dicts produced by protocol.decode_samples():
    {"t": sample time in clocks, "seg": segment (trigger) number, "trig": bool, "v": [int per signal]}
"""


def _id(n):
    s, n = "", n + 1
    while n:
        n, r = divmod(n - 1, 94)
        s += chr(33 + r)
    return s


def write(path, signals, rows, clk_mhz, note=""):
    """signals: list of (name, width)."""
    period_ps = int(round(1e6 / clk_mhz))
    n = len(signals)
    tid, sid = _id(n), _id(n + 1)
    with open(path, "w") as f:
        f.write(f"$comment revealctl {note} $end\n")
        f.write("$timescale 1ps $end\n$scope module reveal $end\n")
        for i, (name, w) in enumerate(signals):
            f.write(f"$var wire {w} {_id(i)} {name} $end\n")
        f.write(f"$var wire 1 {tid} reveal_trigger $end\n")
        f.write(f"$var integer 32 {sid} reveal_segment $end\n$upscope $end\n$enddefinitions $end\n")
        prev = [None] * n
        last_t, prev_trig, prev_seg = None, None, None
        for r in rows:
            t = r["t"]
            if last_t is not None and t <= last_t:
                t = last_t + 1                      # never go back in time
            out = []
            for i, (name, w) in enumerate(signals):
                v = r["v"][i]
                if v != prev[i]:
                    prev[i] = v
                    out.append(f"{v}{_id(i)}" if w == 1 else f"b{v:b} {_id(i)}")
            if r["trig"] != prev_trig:
                prev_trig = r["trig"]
                out.append(f"{int(r['trig'])}{tid}")
            if r["seg"] != prev_seg:
                prev_seg = r["seg"]
                out.append(f"b{r['seg']:b} {sid}")
            # one time block per sample (also unchanged ones: keeps sample counting exact)
            f.write(f"#{t * period_ps}\n" + "".join(o + "\n" for o in out))
            last_t = t
        if last_t is not None:
            f.write(f"#{(last_t + 1) * period_ps}\n")


def write_txt(path, signals, rows):
    with open(path, "w") as f:
        f.write("sample\ttime\tsegment\ttrigger\t" + "\t".join(n for n, _ in signals) + "\n")
        for i, r in enumerate(rows):
            vals = "\t".join(f"{v:0{max(1, (w + 3) // 4)}x}" for v, (_, w) in zip(r["v"], signals))
            f.write(f"{i}\t{r['t']}\t{r['seg']}\t{'T' if r['trig'] else ''}\t{vals}\n")
