"""revealctl GUI - Tk front end for the revealctl Rust library (revealctl_rs).

    python -m revealctl.gui [--rvl reveal.rvl] [--rvs reveal.rvs] [--impl impl1] [--replay trace.log]

Analyzer (Reveal Analyzer replacement):
  LA Trigger tab   TU operators/values, TE expressions/enables, trigger options
  LA Waveform tab  captured samples (wheel = scroll, Ctrl+wheel / +/- = zoom, click = cursor)
  Run / Manual / Stop drive the core like the Analyzer's toolbar; export writes VCD or text.
Inserter (Reveal Inserter replacement):
  Inserter tab     signal tree of a synthesized design, trace list, trigger units/expressions,
                   core options -> check -> reveal.rvl + reveal.rvs -> open in the analyzer.

Everything runs in the Rust library; build it with rust/build_python.sh
(`pip install rust/target/wheels/revealctl_rs-*.whl`). The previous pure-Python GUI is
revealctl/gui_py.py.
"""
import argparse
import json
import os
import queue
import threading
import time
import tkinter as tk
import traceback
import types
from tkinter import filedialog, messagebox, simpledialog, ttk

try:
    import revealctl_rs as rs
except ImportError as e:  # pragma: no cover
    raise SystemExit("revealctl GUI: the Rust library is not installed (revealctl_rs).\n"
                     "  build it:  rust/build_python.sh   (needs cargo; see rust/README.md)\n"
                     f"  ({e})")

OPS = ["==", "!=", ">", ">=", "<", "<=", "rising edge", "falling edge"]
EDGE = ("rising edge", "falling edge")
INS_OPS = ["==", "!=", ">", ">=", "<", "<=", "rise", "fall", "serial"]
DEPTHS = [str(1 << k) for k in range(4, 17)]


def fmt_value(t):
    """TU value/mask -> text for the entry (hex if the don't-cares are nibble aligned)."""
    if t.op_name in EDGE or t.serial or t.width < 4:
        bits = "".join("x" if (t.mask >> i) & 1 else str((t.value >> i) & 1) for i in reversed(range(t.width)))
        return "0b" + bits
    nd = (t.width + 3) // 4
    out = ""
    for i in reversed(range(nd)):
        m = (t.mask >> (4 * i)) & 0xF
        if m == 0xF:
            out += "x"
        elif m:
            return "0b" + "".join("x" if (t.mask >> k) & 1 else str((t.value >> k) & 1)
                                  for k in reversed(range(t.width)))
        else:
            out += f"{(t.value >> (4 * i)) & 0xF:X}"
    return "0x" + out


def ns(d):
    return types.SimpleNamespace(**d)


class Waveform(tk.Frame):
    NAME_W = 190
    ROW_H = 24

    def __init__(self, master):
        super().__init__(master)
        self.sigs, self.rows = [], []
        self.zoom = 12.0            # pixels per sample
        self.first = 0.0            # first visible sample
        self.cursor = None
        self.names = tk.Canvas(self, width=self.NAME_W, bg="#1e1e1e", highlightthickness=0)
        self.wave = tk.Canvas(self, bg="#111", highlightthickness=0)
        self.hbar = ttk.Scrollbar(self, orient="horizontal", command=self._scroll)
        self.names.grid(row=0, column=0, sticky="ns")
        self.wave.grid(row=0, column=1, sticky="nsew")
        self.hbar.grid(row=1, column=1, sticky="ew")
        bar = ttk.Frame(self)
        bar.grid(row=1, column=0, sticky="w")
        ttk.Button(bar, text="−", width=3, command=lambda: self._zoom(0.5)).pack(side="left")
        ttk.Button(bar, text="+", width=3, command=lambda: self._zoom(2)).pack(side="left")
        ttk.Button(bar, text="fit", width=4, command=self.fit).pack(side="left")
        self.grid_columnconfigure(1, weight=1)
        self.grid_rowconfigure(0, weight=1)
        self.wave.bind("<Configure>", lambda e: self.redraw())
        self.wave.bind("<Button-1>", self._click)
        for w in (self.wave, self.names):
            w.bind("<MouseWheel>", self._wheel)
            w.bind("<Button-4>", lambda e: self._wheel(e, 1))
            w.bind("<Button-5>", lambda e: self._wheel(e, -1))

    # -- data -------------------------------------------------------------------
    def show(self, sigs, rows):
        self.sigs, self.rows = sigs, rows
        self.cursor = next((i for i, r in enumerate(rows) if r["trig"]), None)
        self.fit()

    def fit(self):
        w = max(self.wave.winfo_width(), 200)
        self.zoom = max(0.05, w / max(1, len(self.rows)))
        self.first = 0
        self.redraw()

    def _zoom(self, f, at=None):
        w = max(self.wave.winfo_width(), 1)
        centre = self.first + (at if at is not None else w / 2) / self.zoom
        self.zoom = min(80.0, max(0.05, self.zoom * f))
        self.first = centre - (at if at is not None else w / 2) / self.zoom
        self.redraw()

    def _scroll(self, *a):
        n = len(self.rows)
        vis = self.wave.winfo_width() / self.zoom
        if a[0] == "moveto":
            self.first = float(a[1]) * n
        elif a[0] == "scroll":
            step = vis * 0.9 if a[2] == "pages" else vis * 0.1
            self.first += int(a[1]) * step
        self.redraw()

    def _wheel(self, e, d=None):
        d = d if d is not None else (1 if e.delta > 0 else -1)
        if e.state & 0x4:                       # Ctrl: zoom around the mouse
            self._zoom(2 if d > 0 else 0.5, at=e.x if e.widget is self.wave else None)
        else:
            self.first -= d * self.wave.winfo_width() / self.zoom * 0.1
            self.redraw()

    def _click(self, e):
        if self.rows:
            self.cursor = min(len(self.rows) - 1, max(0, int(self.first + e.x / self.zoom)))
            self.redraw()

    # -- drawing ----------------------------------------------------------------
    def redraw(self):
        c, nc = self.wave, self.names
        c.delete("all")
        nc.delete("all")
        n = len(self.rows)
        W = c.winfo_width()
        H = self.ROW_H
        top = 22
        if not n:
            c.create_text(W / 2, 40, text="no data - run a capture", fill="#888")
            self.hbar.set(0, 1)
            return
        vis = W / self.zoom
        self.first = max(0.0, min(self.first, max(0.0, n - vis)))
        self.hbar.set(self.first / n, min(1.0, (self.first + vis) / n))
        s0 = int(self.first)
        s1 = min(n, int(self.first + vis) + 2)

        def x(i):
            return (i - self.first) * self.zoom

        # ruler, segment boundaries, trigger markers
        step = max(1, int(10 ** len(str(int(80 / self.zoom))) / 10) if self.zoom < 80 else 1)
        while step * self.zoom < 60:
            step *= 2
        for i in range((s0 // step) * step, s1, step):
            c.create_line(x(i), 0, x(i), top - 6, fill="#666")
            c.create_text(x(i) + 2, 2, text=str(i), anchor="nw", fill="#999", font=("TkDefaultFont", 8))
        for i in range(max(s0, 1), s1):
            if self.rows[i]["seg"] != self.rows[i - 1]["seg"]:
                c.create_line(x(i), 0, x(i), 2000, fill="#4a6fa5", dash=(4, 3))
        for i in range(s0, s1):
            if self.rows[i]["trig"]:
                c.create_line(x(i + 0.5), top - 4, x(i + 0.5), 2000, fill="#e04040", width=2)
        cur = self.rows[self.cursor] if self.cursor is not None and self.cursor < n else None
        nc.create_text(6, 4, anchor="nw", fill="#bbb", font=("TkDefaultFont", 8),
                       text=f"cursor {self.cursor}" + (f"  seg {cur['seg']}" if cur else ""))
        for k, (name, w) in enumerate(self.sigs):
            y0 = top + k * H + 3
            y1 = y0 + H - 8
            ym = (y0 + y1) / 2
            val = f"  = {cur['v'][k]:X}" if cur else ""
            nc.create_text(6, ym, anchor="w", fill="#ddd", text=f"{name}{val}", font=("TkFixedFont", 9))
            c.create_line(0, y1 + 4, W, y1 + 4, fill="#222")
            i = s0
            while i < s1:
                v = self.rows[i]["v"][k]
                j = i + 1
                while j < s1 and self.rows[j]["v"][k] == v:
                    j += 1
                xa, xb = x(i), x(j)
                if w == 1:
                    y = y0 if v else y1
                    c.create_line(xa, y, xb, y, fill="#5fd35f")
                    if j < s1 and self.rows[j]["v"][k] != v:
                        c.create_line(xb, y0, xb, y1, fill="#5fd35f")
                else:
                    d = min(3, (xb - xa) / 2)
                    c.create_polygon(xa, ym, xa + d, y0, xb - d, y0, xb, ym, xb - d, y1, xa + d, y1,
                                     outline="#5fb0d3", fill="")
                    txt = f"{v:X}"
                    if xb - xa > 7 * len(txt) + 6:
                        c.create_text(max(xa, 0) / 2 + min(xb, W) / 2, ym, text=txt, fill="#cde",
                                      font=("TkFixedFont", 8))
                i = j
        if self.cursor is not None and s0 <= self.cursor < s1:
            c.create_line(x(self.cursor + 0.5), 0, x(self.cursor + 0.5), 2000, fill="#e0c040")
        self.names.configure(height=top + len(self.sigs) * H + 10)



class App(tk.Tk):
    def __init__(self, args):
        super().__init__()
        self.title("revealctl")
        sw, sh = self.winfo_screenwidth(), self.winfo_screenheight()
        self.geometry(f"{min(1500, sw - 60)}x{min(980, sh - 90)}")
        self.args = args
        self.core = None
        self.result = None
        self.worker = None
        self.q = queue.Queue()
        self.stop_req = threading.Event()
        self.manual_req = threading.Event()
        self.design = None
        self.spec = self._empty_spec()
        self.last_rvl = None
        self._build()
        if args.rvl:
            self.load(args.rvl, args.rvs)
        if args.impl:
            self.ins_load(args.impl)
        self.after(100, self._pump)

    # -- layout -----------------------------------------------------------------
    def _build(self):
        top = ttk.Frame(self, padding=4)
        top.pack(fill="x")
        self.rvl_var = tk.StringVar()
        self.rvs_var = tk.StringVar()
        ttk.Label(top, text=".rvl").pack(side="left")
        ttk.Entry(top, textvariable=self.rvl_var, width=40).pack(side="left", padx=2)
        ttk.Button(top, text="Open…", command=self._open).pack(side="left")
        ttk.Label(top, text="  .rvs").pack(side="left")
        ttk.Entry(top, textvariable=self.rvs_var, width=28).pack(side="left", padx=2)
        ttk.Button(top, text="Load", command=lambda: self.load(self.rvl_var.get(), self.rvs_var.get() or None)
                   ).pack(side="left")
        ttk.Label(top, text=f"   revealctl_rs {rs.__version__}" + ("   [replay]" if self.args.replay else ""),
                  foreground="#888").pack(side="right")
        self.status = tk.StringVar(value="Ready")
        bar = ttk.Frame(self, padding=(4, 0))
        bar.pack(fill="x")
        self.b_run = ttk.Button(bar, text="▶ Run", command=self.run)
        self.b_man = ttk.Button(bar, text="Manual trigger", command=self.manual_req.set, state="disabled")
        self.b_stop = ttk.Button(bar, text="■ Stop", command=self.stop_req.set, state="disabled")
        self.b_info = ttk.Button(bar, text="Check core", command=self.check)
        for b in (self.b_run, self.b_man, self.b_stop, self.b_info):
            b.pack(side="left", padx=2)
        ttk.Button(bar, text="Export VCD…", command=lambda: self.export("vcd")).pack(side="left", padx=(20, 2))
        ttk.Button(bar, text="Export text…", command=lambda: self.export("txt")).pack(side="left")
        ttk.Label(bar, textvariable=self.status, foreground="#2a6").pack(side="left", padx=12)

        self.logbox = tk.Text(self, height=5, bg="#f7f7f7", font=("TkFixedFont", 9))
        self.logbox.pack(side="bottom", fill="x", padx=4, pady=(0, 4))
        self.nb = ttk.Notebook(self)
        self.nb.pack(fill="both", expand=True, padx=4, pady=4)
        self.ins_tab = ttk.Frame(self.nb, padding=6)
        self.trig_tab = ttk.Frame(self.nb, padding=6)
        self.wave = Waveform(self.nb)
        self.nb.add(self.ins_tab, text="Inserter")
        self.nb.add(self.trig_tab, text="LA Trigger")
        self.nb.add(self.wave, text="LA Waveform")
        self._build_inserter()
        self.nb.select(self.trig_tab)

    def _open(self):
        p = filedialog.askopenfilename(filetypes=[("Reveal Inserter", "*.rvl"), ("all", "*")])
        if p:
            rvs = p[:-4] + ".rvs"
            self.load(p, rvs if os.path.exists(rvs) else None)

    def log(self, msg):
        self.logbox.insert("end", msg.rstrip() + "\n")
        self.logbox.see("end")

    # ======================================================================= analyzer
    def load(self, rvl, rvs=None):
        try:
            if rvs:
                core, settings = rs.load_rvs(rvl, rvs)
            else:
                core = rs.load_rvl(rvl)
                settings = dict(and_all=False, final_count=0, samples=0, triggers=1, position="pre")
        except Exception as e:
            messagebox.showerror("revealctl", f"cannot load: {e}")
            return
        self.core = ns(core)
        core = self.core
        core.tus = [ns(t) for t in core.tus]
        core.tes = [ns(t) for t in core.tes]
        settings = ns(settings)
        self.rvl_var.set(rvl)
        self.rvs_var.set(rvs or "")
        for w in self.trig_tab.winfo_children():
            w.destroy()
        f = self.trig_tab
        tus = ttk.LabelFrame(f, text="Trigger Unit", padding=4)
        tus.pack(fill="x")
        for col, h in enumerate(("Name", "Signals (MSB:LSB)", "Bits", "Operator", "Value")):
            ttk.Label(tus, text=h, font=("TkDefaultFont", 9, "bold")).grid(row=0, column=col, sticky="w", padx=4)
        self.tu_w = []
        for i, t in enumerate(core.tus, 1):
            ttk.Label(tus, text=t.name).grid(row=i, column=0, sticky="w", padx=4)
            ttk.Label(tus, text=t.signals.replace("(BUS)", "")).grid(row=i, column=1, sticky="w", padx=4)
            ttk.Label(tus, text=str(t.width)).grid(row=i, column=2, sticky="w", padx=4)
            op = tk.StringVar(value=t.op_name)
            cb = ttk.Combobox(tus, textvariable=op, values=OPS, width=13, state="readonly")
            if t.serial:
                cb.configure(values=["serial compare"], state="disabled")
            cb.grid(row=i, column=3, padx=4, pady=1)
            val = tk.StringVar(value=fmt_value(t))
            ttk.Entry(tus, textvariable=val, width=40).grid(row=i, column=4, sticky="w", padx=4)
            self.tu_w.append((t, op, val))
        tus.grid_columnconfigure(4, weight=1)

        tes = ttk.LabelFrame(f, text="Trigger Expression", padding=4)
        tes.pack(fill="x", pady=6)
        for col, h in enumerate(("On", "Name", "Expression", "Max seq.", "Max count", "RAM")):
            ttk.Label(tes, text=h, font=("TkDefaultFont", 9, "bold")).grid(row=0, column=col, sticky="w", padx=4)
        self.te_w = []
        for i, t in enumerate(core.tes, 1):
            en = tk.BooleanVar(value=t.enable or (i == 1 and not any(x.enable for x in core.tes)))
            ttk.Checkbutton(tes, variable=en).grid(row=i, column=0)
            ttk.Label(tes, text=t.name).grid(row=i, column=1, sticky="w", padx=4)
            ex = tk.StringVar(value=t.expr or "TU1")
            ttk.Entry(tes, textvariable=ex, width=60).grid(row=i, column=2, sticky="we", padx=4, pady=1)
            ttk.Label(tes, text=str(t.max_seq)).grid(row=i, column=3)
            ttk.Label(tes, text=str(t.max_cnt)).grid(row=i, column=4)
            ttk.Label(tes, text="EBR" if t.resource else "slices").grid(row=i, column=5)
            self.te_w.append((t, en, ex))
        tes.grid_columnconfigure(2, weight=1)

        opt = ttk.Frame(f)
        opt.pack(fill="x")
        left = ttk.LabelFrame(opt, text="Trigger Options", padding=4)
        left.pack(side="left", fill="both", expand=True)
        self.and_all = tk.StringVar(value="AND All" if settings.and_all else "OR All")
        ttk.Label(left, text="Enable TE:").grid(row=0, column=0, sticky="w")
        ttk.Combobox(left, textvariable=self.and_all, values=["OR All", "AND All"], width=9,
                     state="readonly").grid(row=0, column=1, sticky="w")
        S = [core.depth]
        if core.capture_mode:
            S = [1 << k for k in range(core.min_samples.bit_length() - 1, core.depth.bit_length())
                 if core.min_samples <= 1 << k <= core.depth]
        self.samples = tk.StringVar(value=str(settings.samples if settings.samples in S else core.depth))
        self.triggers = tk.StringVar(value=str(settings.triggers))
        ttk.Label(left, text="Samples per trigger:").grid(row=1, column=0, sticky="w")
        ttk.Combobox(left, textvariable=self.samples, values=[str(x) for x in S], width=9,
                     state="readonly" if core.capture_mode else "disabled").grid(row=1, column=1, sticky="w")
        ttk.Label(left, text="Number of triggers:").grid(row=2, column=0, sticky="w")
        ttk.Spinbox(left, textvariable=self.triggers, from_=1, to=core.depth // core.min_samples, width=8,
                    state="normal" if core.capture_mode else "disabled").grid(row=2, column=1, sticky="w")
        self.final_on = tk.BooleanVar(value=bool(settings.final_count))
        self.final_n = tk.StringVar(value=str(settings.final_count or 1))
        st = "normal" if core.event_cnt else "disabled"
        ttk.Checkbutton(left, text=f"Final event counter (max {core.event_cnt or '-'})", variable=self.final_on,
                        state=st).grid(row=3, column=0, sticky="w")
        ttk.Spinbox(left, textvariable=self.final_n, from_=1, to=max(1, core.event_cnt), width=8,
                    state=st).grid(row=3, column=1, sticky="w")

        right = ttk.LabelFrame(opt, text="Trigger Position / Run", padding=4)
        right.pack(side="left", fill="both", expand=True, padx=(6, 0))
        self.pos = tk.StringVar(value=str(settings.position))
        ttk.Label(right, text="Position:").grid(row=0, column=0, sticky="w")
        ttk.Combobox(right, textvariable=self.pos, values=["pre", "center", "post"], width=9
                     ).grid(row=0, column=1, sticky="w")
        ttk.Label(right, text="or N samples before").grid(row=0, column=2, sticky="w")
        self.timeout = tk.StringVar(value="")
        ttk.Label(right, text="Timeout s:").grid(row=1, column=0, sticky="w")
        ttk.Entry(right, textvariable=self.timeout, width=9).grid(row=1, column=1, sticky="w")
        self.clk = tk.StringVar(value="50")
        ttk.Label(right, text="Sample clock MHz:").grid(row=2, column=0, sticky="w")
        ttk.Entry(right, textvariable=self.clk, width=9).grid(row=2, column=1, sticky="w")
        self.ts_time = tk.BooleanVar(value=False)
        ttk.Checkbutton(right, text="timestamp as time axis", variable=self.ts_time,
                        state="normal" if core.timestamp else "disabled").grid(row=3, column=0, columnspan=2,
                                                                               sticky="w")
        info = (f"core {core.name}: depth {core.depth}, "
                f"{'multiple' if core.capture_mode else 'single'} trigger capture, "
                f"{core.sample_width}-bit samples, signature 0x{core.signature:08x}")
        ttk.Label(f, text=info, foreground="#666").pack(anchor="w", pady=(8, 0))
        self.log(f"loaded {rvl}" + (f" + {rvs}" if rvs else ""))

    def _options(self):
        """Form -> trigger options for the Rust library (CLI option names)."""
        # the .rvs gives the TU/TE names the form uses; the form values override its values
        o = dict(rvs=self.rvs_var.get().strip() or None, op=[], tu=[], te=[], te_off=[])
        for t, op, val in self.tu_w:
            if not t.serial:
                o["op"].append(f"{t.name}={op.get()}")
            o["tu"].append(f"{t.name}={val.get().strip() or '0'}")
        for t, en, ex in self.te_w:
            if en.get():
                o["te"].append(f"{t.name}={ex.get()}")
            else:
                o["te_off"].append(t.name)
        o["and_all"] = self.and_all.get() == "AND All"
        o["or_all"] = not o["and_all"]
        o["final_count"] = int(self.final_n.get()) if self.final_on.get() else 0
        if self.core.capture_mode:
            o["samples"] = int(self.samples.get())
            o["triggers"] = int(self.triggers.get() or 1)
        o["pos"] = self.pos.get().strip() or "pre"
        return o

    def _analyzer(self):
        return rs.Analyzer(url=self.args.url, freq_mhz=self.args.freq_mhz, replay=self.args.replay)

    def _busy(self, on):
        self.b_run.configure(state="disabled" if on else "normal")
        self.b_info.configure(state="disabled" if on else "normal")
        self.b_man.configure(state="normal" if on else "disabled")
        self.b_stop.configure(state="normal" if on else "disabled")

    def _start(self, target):
        if self.worker and self.worker.is_alive():
            return
        self.stop_req.clear()
        self.manual_req.clear()
        self._busy(True)
        self.worker = threading.Thread(target=self._guard, args=(target,), daemon=True)
        self.worker.start()

    def _guard(self, target):
        try:
            target()
        except Exception as e:
            self.q.put(("log", "".join(traceback.format_exception_only(type(e), e))))
            self.q.put(("status", f"error: {e}"))
        finally:
            self.q.put(("idle", None))

    def check(self):
        if not self.core:
            return
        rvl = self.rvl_var.get()

        def work():
            sig, want, por = self._analyzer().check(rvl)
            ok = sig == want
            self.q.put(("log", f"signature chip=0x{sig:08x} rvl=0x{want:08x} {'OK' if ok else 'MISMATCH'}"
                               + (f", POR status {por}" if por else "")))
            self.q.put(("status", "core OK" if ok else "signature MISMATCH"))
        self._start(work)

    def run(self):
        if not self.core:
            return
        rvl = self.rvl_var.get()
        try:
            opts = self._options()
            prep = rs.prepare(rvl, opts)            # validates everything before touching the core
            timeout = float(self.timeout.get()) if self.timeout.get().strip() else None
            clk = float(self.clk.get())
        except Exception as e:
            messagebox.showerror("revealctl", str(e))
            return
        for line in prep["describe"]:
            self.log(line)
        ts_time = self.ts_time.get()

        def manual():
            if self.manual_req.is_set():
                self.manual_req.clear()
                return True
            return False

        def work():
            cap = self._analyzer().capture(rvl, opts, timeout=timeout, use_timestamp=ts_time,
                                           on_status=lambda m: self.q.put(("status", m)),
                                           stop=self.stop_req.is_set, manual=manual)
            if cap is None:
                return
            self.q.put(("data", (cap, cap.signals, cap.rows, clk, cap.note)))
            if cap.replay:
                self.q.put(("log", f"replay: {cap.replay[0]} JTAG operations matched the recording"))
        self._start(work)

    def export(self, kind):
        if not self.result:
            messagebox.showinfo("revealctl", "nothing captured yet")
            return
        cap, sigs, rows, clk, note = self.result
        p = filedialog.asksaveasfilename(defaultextension="." + kind,
                                         filetypes=[("VCD", "*.vcd")] if kind == "vcd" else [("text", "*.txt")])
        if not p:
            return
        if kind == "vcd":
            cap.write_vcd(p, clk)
        else:
            cap.write_txt(p)
        self.log(f"exported {p}")

    # ======================================================================= inserter
    @staticmethod
    def _empty_spec():
        return {"core": {"clock": "", "depth": 1024, "trace": []}, "tu": [], "te": [{"expr": "TU1"}]}

    def _build_inserter(self):
        f = self.ins_tab
        row = ttk.Frame(f)
        row.pack(fill="x")
        self.impl_var = tk.StringVar()
        ttk.Label(row, text="Synthesized design (impl dir):").pack(side="left")
        ttk.Entry(row, textvariable=self.impl_var, width=50).pack(side="left", padx=2)
        ttk.Button(row, text="Browse…", command=self._ins_browse).pack(side="left")
        ttk.Button(row, text="Load", command=lambda: self.ins_load(self.impl_var.get())).pack(side="left")
        ttk.Button(row, text="Synthesize (no core)…", command=self._ins_synth).pack(side="left", padx=8)
        self.design_info = tk.StringVar(value="no design loaded")
        ttk.Label(f, textvariable=self.design_info, foreground="#666").pack(anchor="w", pady=2)

        pw = ttk.PanedWindow(f, orient="horizontal")
        pw.pack(fill="both", expand=True)
        # --- signal tree
        lf = ttk.LabelFrame(pw, text="Signals", padding=4)
        pw.add(lf, weight=2)
        fr = ttk.Frame(lf)
        fr.pack(fill="x")
        ttk.Label(fr, text="filter").pack(side="left")
        self.sig_filter = tk.StringVar()
        self.sig_filter.trace_add("write", lambda *_: self._ins_fill_tree())
        ttk.Entry(fr, textvariable=self.sig_filter, width=24).pack(side="left", padx=2, fill="x", expand=True)
        bb = ttk.Frame(lf)
        bb.pack(side="bottom", fill="x")
        self.tree = ttk.Treeview(lf, columns=("w", "notes"), selectmode="extended", height=8)
        self.tree.heading("#0", text="signal")
        self.tree.heading("w", text="bits")
        self.tree.heading("notes", text="notes")
        self.tree.column("#0", width=200)
        self.tree.column("w", width=40, anchor="e")
        self.tree.column("notes", width=170)
        self.tree.tag_configure("bad", foreground="#a33")
        self.tree.tag_configure("rtl", foreground="#777")
        self.tree.pack(fill="both", expand=True, pady=2)
        self.tree.bind("<Double-1>", lambda e: self._ins_add_trace())
        ttk.Button(bb, text="→ Trace", command=self._ins_add_trace).pack(side="left")
        ttk.Button(bb, text="→ new TU", command=self._ins_add_tu_from_tree).pack(side="left", padx=2)
        ttk.Button(bb, text="clock", command=lambda: self._ins_set_from_tree(self.c_clock)).pack(side="left")
        ttk.Button(bb, text="sample enable", command=lambda: self._ins_set_from_tree(self.c_se)).pack(side="left", padx=2)

        # --- right side: actions (always visible), then Core/Trace and Triggers sub-tabs
        rside = ttk.Frame(pw)
        pw.add(rside, weight=3)
        act = ttk.Frame(rside)
        act.pack(side="bottom", fill="x", pady=(4, 0))
        sub = ttk.Notebook(rside)
        sub.pack(fill="both", expand=True)
        rf = ttk.Frame(sub, padding=4)
        rt = ttk.Frame(sub, padding=4)
        sub.add(rf, text="Core / Trace")
        sub.add(rt, text="Triggers")
        core = ttk.LabelFrame(rf, text="Core", padding=4)
        core.pack(fill="x")
        self.c_name, self.c_clock, self.c_depth = tk.StringVar(), tk.StringVar(), tk.StringVar(value="1024")
        self.c_mem, self.c_cap, self.c_min = tk.StringVar(value="EBR"), tk.StringVar(value="single"), tk.StringVar(value="8")
        self.c_ts, self.c_inc, self.c_se = tk.StringVar(value="0"), tk.BooleanVar(), tk.StringVar()
        self.c_final, self.c_radix = tk.StringVar(value="0"), tk.StringVar(value="bin")
        self.c_tout, self.c_tout_net = tk.BooleanVar(), tk.StringVar()
        self.clock_cb = None
        cells = [("name", ttk.Entry(core, textvariable=self.c_name, width=18)),
                 ("clock", ttk.Combobox(core, textvariable=self.c_clock, width=18)),
                 ("depth", ttk.Combobox(core, textvariable=self.c_depth, values=DEPTHS, width=7, state="readonly")),
                 ("trace memory", ttk.Combobox(core, textvariable=self.c_mem, values=["EBR", "DRAM"], width=6, state="readonly")),
                 ("capture", ttk.Combobox(core, textvariable=self.c_cap, values=["single", "multiple"], width=8, state="readonly")),
                 ("min samples", ttk.Entry(core, textvariable=self.c_min, width=7)),
                 ("timestamp bits", ttk.Entry(core, textvariable=self.c_ts, width=7)),
                 ("sample enable (!=low)", ttk.Entry(core, textvariable=self.c_se, width=18)),
                 ("final counter", ttk.Entry(core, textvariable=self.c_final, width=7)),
                 ("TU radix", ttk.Combobox(core, textvariable=self.c_radix, values=["bin", "oct", "dec", "hex"], width=5, state="readonly")),
                 ("trigger out net", ttk.Entry(core, textvariable=self.c_tout_net, width=18))]
        self.clock_cb = cells[1][1]
        for k, (lab, w) in enumerate(cells):
            r, c = divmod(k, 3)
            ttk.Label(core, text=lab).grid(row=r, column=2 * c, sticky="e", padx=(6, 2))
            w.grid(row=r, column=2 * c + 1, sticky="w", pady=1)
        ttk.Checkbutton(core, text="include trigger signals", variable=self.c_inc).grid(row=4, column=0, columnspan=2, sticky="w")
        ttk.Checkbutton(core, text="trigger out", variable=self.c_tout).grid(row=4, column=2, columnspan=2, sticky="w")

        tr = ttk.LabelFrame(rf, text="Trace (sample bit 0 first)", padding=4)
        tr.pack(fill="both", expand=True, pady=4)
        self.trace_lb = tk.Listbox(tr, height=8, selectmode="extended", font=("TkFixedFont", 9))
        self.trace_lb.pack(side="left", fill="both", expand=True)
        tb = ttk.Frame(tr)
        tb.pack(side="left", fill="y", padx=4)
        for txt, cmd in (("▲", lambda: self._ins_move(-1)), ("▼", lambda: self._ins_move(1)),
                         ("remove", self._ins_trace_remove), ("group…", self._ins_group), ("edit…", self._ins_trace_edit)):
            ttk.Button(tb, text=txt, width=8, command=cmd).pack(pady=1)
        self.trace_width = tk.StringVar()
        ttk.Label(tb, textvariable=self.trace_width, foreground="#666").pack(pady=4)

        tuf = ttk.LabelFrame(rt, text="Trigger units", padding=4)
        tuf.pack(fill="x")
        self.tu_tree = ttk.Treeview(tuf, columns=("sig", "op", "val"), height=3, show="headings")
        for c, h, w in (("sig", "signals", 260), ("op", "op", 60), ("val", "default value", 140)):
            self.tu_tree.heading(c, text=h)
            self.tu_tree.column(c, width=w)
        self.tu_tree.pack(fill="x")
        self.tu_tree.bind("<<TreeviewSelect>>", lambda e: self._ins_tu_pick())
        ef = ttk.Frame(tuf)
        ef.pack(fill="x", pady=2)
        self.e_tu_name, self.e_tu_sigs, self.e_tu_op, self.e_tu_val = (tk.StringVar(), tk.StringVar(),
                                                                       tk.StringVar(value="=="), tk.StringVar())
        ttk.Label(ef, text="name").pack(side="left")
        ttk.Entry(ef, textvariable=self.e_tu_name, width=8).pack(side="left", padx=2)
        ttk.Label(ef, text="signals").pack(side="left")
        ttk.Entry(ef, textvariable=self.e_tu_sigs, width=26).pack(side="left", padx=2)
        ttk.Combobox(ef, textvariable=self.e_tu_op, values=INS_OPS, width=6, state="readonly").pack(side="left")
        ttk.Label(ef, text="value").pack(side="left")
        ttk.Entry(ef, textvariable=self.e_tu_val, width=14).pack(side="left", padx=2)
        ef = ttk.Frame(tuf)
        ef.pack(fill="x")
        ttk.Button(ef, text="add", command=lambda: self._ins_tu_set(None)).pack(side="left")
        ttk.Button(ef, text="update", command=lambda: self._ins_tu_set(self._sel(self.tu_tree))).pack(side="left")
        ttk.Button(ef, text="remove", command=lambda: self._ins_del(self.tu_tree, "tu")).pack(side="left")

        tef = ttk.LabelFrame(rt, text="Trigger expressions", padding=4)
        tef.pack(fill="x", pady=4)
        self.te_tree = ttk.Treeview(tef, columns=("expr", "seq", "cnt", "mem"), height=2, show="headings")
        for c, h, w in (("expr", "expression", 300), ("seq", "max seq.", 60), ("cnt", "max count", 70), ("mem", "RAM", 50)):
            self.te_tree.heading(c, text=h)
            self.te_tree.column(c, width=w)
        self.te_tree.pack(fill="both", expand=True)
        self.te_tree.bind("<<TreeviewSelect>>", lambda e: self._ins_te_pick())
        ef = ttk.Frame(tef)
        ef.pack(fill="x", pady=2)
        self.e_te_expr, self.e_te_seq, self.e_te_cnt, self.e_te_mem = (tk.StringVar(value="TU1"), tk.StringVar(),
                                                                       tk.StringVar(), tk.StringVar(value="EBR"))
        ttk.Label(ef, text="expr").pack(side="left")
        ttk.Entry(ef, textvariable=self.e_te_expr, width=30).pack(side="left", padx=2)
        ttk.Label(ef, text="max seq").pack(side="left")
        ttk.Entry(ef, textvariable=self.e_te_seq, width=4).pack(side="left", padx=2)
        ttk.Label(ef, text="max count").pack(side="left")
        ttk.Entry(ef, textvariable=self.e_te_cnt, width=6).pack(side="left", padx=2)
        ttk.Combobox(ef, textvariable=self.e_te_mem, values=["EBR", "slice"], width=6, state="readonly").pack(side="left")
        ef = ttk.Frame(tef)
        ef.pack(fill="x")
        ttk.Button(ef, text="add", command=lambda: self._ins_te_set(None)).pack(side="left")
        ttk.Button(ef, text="update", command=lambda: self._ins_te_set(self._sel(self.te_tree))).pack(side="left")
        ttk.Button(ef, text="remove", command=lambda: self._ins_del(self.te_tree, "te")).pack(side="left")

        act2 = ttk.Frame(rside)
        act2.pack(side="bottom", fill="x", before=act)
        ttk.Button(act2, text="Open spec…", command=self._ins_open_spec).pack(side="left")
        ttk.Button(act2, text="Save spec…", command=self._ins_save_spec).pack(side="left", padx=2)
        ttk.Button(act2, text="Import .rvl…", command=self._ins_import).pack(side="left")
        self.ins_diamond = tk.BooleanVar(value=False)
        ttk.Button(act, text="Check", command=self._ins_check).pack(side="left")
        ttk.Button(act, text="Generate .rvl/.rvs…", command=self._ins_generate).pack(side="left", padx=2)
        ttk.Button(act, text="Open in analyzer", command=self._ins_to_analyzer).pack(side="left")
        ttk.Checkbutton(act, text="also Diamond DRC", variable=self.ins_diamond).pack(side="left", padx=8)

    # -- inserter: design ------------------------------------------------------
    def _ins_browse(self):
        p = filedialog.askdirectory(title="implementation directory (after Synthesize Design)")
        if p:
            self.ins_load(p)

    def ins_load(self, impl):
        try:
            self.design = rs.load_design(impl)
        except Exception as e:
            messagebox.showerror("revealctl", f"cannot load design: {e}")
            return
        d = self.design
        self.impl_var.set(impl)
        self.design_info.set(f"design {d['title']}  top {d['top']}  {d['family'] or '?'} {d['device'] or ''}  "
                             f"{d['entry']}  - {len(d['signals'])} signals" +
                             ("   WARNING: netlist contains a Reveal core, synthesize without it" if d["has_core"] else ""))
        one = [s["name"] for s in d["signals"] if s["width"] == 1]
        self.clock_cb.configure(values=d["clocks"] + [x for x in one if x not in d["clocks"]])
        if not self.c_clock.get() and d["clocks"]:
            self.c_clock.set(d["clocks"][0])
        if not self.c_name.get():
            self.c_name.set(f"{d['top']}_LA0")
        self._ins_fill_tree()
        for w in d["warnings"]:
            self.log("note: " + w)
        self.log(f"design loaded from {impl}")
        self.nb.select(self.ins_tab)

    def _ins_fill_tree(self):
        self.tree.delete(*self.tree.get_children())
        if not self.design:
            return
        flt = self.sig_filter.get().strip().lower()
        nodes = {"": ""}
        for s in self.design["signals"]:
            if flt and flt not in s["name"].lower():
                continue
            parts = s["name"].split("/")
            parent = ""
            for k in range(len(parts) - 1):
                key = "/".join(parts[:k + 1])
                if key not in nodes:
                    nodes[key] = self.tree.insert(nodes[parent], "end", iid="@" + key, text=parts[k], open=True)
                parent = key
            tag = "bad" if not s["buildable"] else "rtl" if s["rtl_only"] else ""
            leaf = s["label"].split("/")[-1]
            self.tree.insert(nodes[parent], "end", iid=s["name"], text=leaf, values=(s["width"], s["notes"]), tags=(tag,))

    def _tree_names(self):
        return [i for i in self.tree.selection() if not i.startswith("@")]

    def _ins_set_from_tree(self, var):
        names = self._tree_names()
        if names:
            var.set(names[0])

    def _ins_synth(self):
        ldf = filedialog.askopenfilename(title="Diamond project", filetypes=[("Diamond project", "*.ldf")])
        if not ldf:
            return
        self.log(f"synthesizing {ldf} without its .rvl (Diamond) ...")

        def work():
            self.q.put(("status", "Diamond synthesis running"))
            impl, rvls = rs.ins_synth(ldf)
            self.q.put(("log", f"synthesis done: {impl}" + (f" (without {', '.join(rvls)})" if rvls else "")))
            self.q.put(("call", lambda: self.ins_load(impl)))
            self.q.put(("status", "synthesis done"))
        self._start(work)

    # -- inserter: trace / TU / TE lists ---------------------------------------
    @staticmethod
    def _item_text(t):
        return t if isinstance(t, str) else f"{t['bus']} = {{{', '.join(t['signals'])}}}"

    def _ins_refresh(self):
        self.trace_lb.delete(0, "end")
        for t in self.spec["core"]["trace"]:
            self.trace_lb.insert("end", self._item_text(t))
        w = 0
        by = {s["name"]: s for s in (self.design["signals"] if self.design else [])}
        for t in self.spec["core"]["trace"]:
            for n in ([t] if isinstance(t, str) else t["signals"]):
                base = n.split("[")[0]
                if "[" in n:
                    a, b = n[n.index("[") + 1:-1].split(":")
                    w += abs(int(a) - int(b)) + 1
                elif base in by:
                    w += by[base]["width"]
        self.trace_width.set(f"{w} bits")
        self.tu_tree.delete(*self.tu_tree.get_children())
        for k, t in enumerate(self.spec["tu"]):
            self.tu_tree.insert("", "end", iid=str(k), values=(f"{t.get('name') or f'TU{k + 1}'}: {', '.join(t['signals'])}",
                                                               t.get("op", "=="), t.get("value", "")))
        self.te_tree.delete(*self.te_tree.get_children())
        for k, t in enumerate(self.spec["te"]):
            self.te_tree.insert("", "end", iid=str(k), values=(f"{t.get('name') or f'TE{k + 1}'}: {t.get('expr', '')}",
                                                               t.get("max_sequence", "auto"), t.get("max_count", "auto"),
                                                               t.get("memory", "EBR")))

    def _ins_add_trace(self):
        have = {t for t in self.spec["core"]["trace"] if isinstance(t, str)}
        for n in self._tree_names():
            if n not in have:
                self.spec["core"]["trace"].append(n)
        self._ins_refresh()

    def _ins_add_tu_from_tree(self):
        names = self._tree_names()
        if names:
            self.e_tu_sigs.set(", ".join(names))
            self.e_tu_name.set("")
            self._ins_tu_set(None)

    def _ins_move(self, d):
        sel = list(self.trace_lb.curselection())
        tr = self.spec["core"]["trace"]
        if len(sel) != 1 or not 0 <= sel[0] + d < len(tr):
            return
        i = sel[0]
        tr[i], tr[i + d] = tr[i + d], tr[i]
        self._ins_refresh()
        self.trace_lb.selection_set(i + d)

    def _ins_trace_remove(self):
        for i in sorted(self.trace_lb.curselection(), reverse=True):
            del self.spec["core"]["trace"][i]
        self._ins_refresh()

    def _ins_group(self):
        sel = list(self.trace_lb.curselection())
        if not sel:
            return
        name = simpledialog.askstring("group", "name of the new trace bus:", parent=self)
        if not name:
            return
        tr = self.spec["core"]["trace"]
        sigs = []
        for i in sel:
            t = tr[i]
            sigs += [t] if isinstance(t, str) else t["signals"]
        for i in sorted(sel, reverse=True):
            del tr[i]
        tr.insert(sel[0], {"bus": name, "signals": sigs})
        self._ins_refresh()

    def _ins_trace_edit(self):
        sel = list(self.trace_lb.curselection())
        if len(sel) != 1:
            return
        tr = self.spec["core"]["trace"]
        cur = tr[sel[0]]
        if not isinstance(cur, str):
            return
        v = simpledialog.askstring("trace entry", "signal or slice, e.g. u_dma/addr[15:8]:", initialvalue=cur, parent=self)
        if v:
            tr[sel[0]] = v.strip()
            self._ins_refresh()

    @staticmethod
    def _sel(tree):
        s = tree.selection()
        return int(s[0]) if s else None

    def _ins_tu_pick(self):
        k = self._sel(self.tu_tree)
        if k is None:
            return
        t = self.spec["tu"][k]
        self.e_tu_name.set(t.get("name", ""))
        self.e_tu_sigs.set(", ".join(t["signals"]))
        self.e_tu_op.set(t.get("op", "=="))
        self.e_tu_val.set(str(t.get("value", "")))

    def _ins_tu_set(self, k):
        sigs = [x.strip() for x in self.e_tu_sigs.get().split(",") if x.strip()]
        if not sigs:
            return
        t = {"signals": sigs, "op": self.e_tu_op.get()}
        if self.e_tu_name.get().strip():
            t["name"] = self.e_tu_name.get().strip()
        if self.e_tu_val.get().strip():
            t["value"] = self.e_tu_val.get().strip()
        if k is None:
            self.spec["tu"].append(t)
        else:
            self.spec["tu"][k] = t
        self._ins_refresh()

    def _ins_te_pick(self):
        k = self._sel(self.te_tree)
        if k is None:
            return
        t = self.spec["te"][k]
        self.e_te_expr.set(t.get("expr", ""))
        self.e_te_seq.set(str(t.get("max_sequence", "")))
        self.e_te_cnt.set(str(t.get("max_count", "")))
        self.e_te_mem.set(t.get("memory", "EBR"))

    def _ins_te_set(self, k):
        t = {"expr": self.e_te_expr.get().strip(), "memory": self.e_te_mem.get()}
        for key, var in (("max_sequence", self.e_te_seq), ("max_count", self.e_te_cnt)):
            if var.get().strip().isdigit():
                t[key] = int(var.get())
        if k is None:
            self.spec["te"].append(t)
        else:
            old = self.spec["te"][k]
            if old.get("name"):
                t["name"] = old["name"]
            self.spec["te"][k] = t
        self._ins_refresh()

    def _ins_del(self, tree, key):
        k = self._sel(tree)
        if k is not None:
            del self.spec[key][k]
            self._ins_refresh()

    # -- inserter: spec <-> form -------------------------------------------------
    def _ins_spec(self):
        """form -> spec dict (same keys as the TOML probe spec)"""
        s = json.loads(json.dumps(self.spec))
        c = s["core"]
        num = lambda v, d=0: int(v) if str(v).strip().lstrip("-").isdigit() else d   # noqa: E731
        c.update(name=self.c_name.get().strip() or None, clock=self.c_clock.get().strip(),
                 depth=num(self.c_depth.get(), 1024), memory=self.c_mem.get(), capture=self.c_cap.get(),
                 timestamp=num(self.c_ts.get()), include_trigger=self.c_inc.get(),
                 final_counter=num(self.c_final.get()), radix=self.c_radix.get())
        if self.c_cap.get() == "multiple":
            c["min_samples"] = num(self.c_min.get(), 8)
        if self.c_se.get().strip():
            c["sample_enable"] = self.c_se.get().strip()
        if self.c_tout.get():
            c["trigger_out"] = {"net": self.c_tout_net.get().strip()}
        for k in [k for k, v in c.items() if v is None]:
            del c[k]
        if self.design:
            s["netlist"] = self.impl_var.get()
        return s

    def _ins_set_form(self, s):
        c = s.get("core", {})
        self.c_name.set(c.get("name", ""))
        self.c_clock.set(c.get("clock", ""))
        self.c_depth.set(str(c.get("depth", 1024)))
        self.c_mem.set(str(c.get("memory", "EBR")).upper())
        self.c_cap.set(c.get("capture", "single"))
        self.c_min.set(str(c.get("min_samples", 8)))
        ts = c.get("timestamp", 0)
        self.c_ts.set(str(int(ts) if not isinstance(ts, bool) else (0 if not ts else int(c.get("depth", 1024)).bit_length())))
        self.c_inc.set(bool(c.get("include_trigger", False)))
        self.c_se.set(c.get("sample_enable", ""))
        self.c_final.set(str(c.get("final_counter", 0)))
        self.c_radix.set(c.get("radix", "bin"))
        to = c.get("trigger_out")
        self.c_tout.set(bool(to))
        self.c_tout_net.set((to or {}).get("net", ""))
        self.spec = {"core": {"trace": list(c.get("trace", []))}, "tu": list(s.get("tu", [])),
                     "te": list(s.get("te", [{"expr": "TU1"}]))}
        for t in self.spec["tu"]:
            if "value" in t:
                t["value"] = str(t["value"]).lower() if isinstance(t["value"], bool) else t["value"]
        self._ins_refresh()

    def _ins_open_spec(self):
        p = filedialog.askopenfilename(filetypes=[("probe spec", "*.toml *.json"), ("all", "*")])
        if not p:
            return
        try:
            s = json.loads(rs.read_spec(p))
        except Exception as e:
            messagebox.showerror("revealctl", str(e))
            return
        self._ins_set_form(s)
        if s.get("netlist"):
            n = s["netlist"] if os.path.isabs(s["netlist"]) else os.path.join(os.path.dirname(p), s["netlist"])
            self.ins_load(n)
        self.log(f"spec loaded from {p}")

    def _ins_save_spec(self):
        p = filedialog.asksaveasfilename(defaultextension=".toml", filetypes=[("TOML", "*.toml"), ("JSON", "*.json")])
        if not p:
            return
        s = self._ins_spec()
        net = s.pop("netlist", None)
        if net:
            rel = os.path.relpath(net, os.path.dirname(os.path.abspath(p)))
            net = rel if rel.count("..") <= 2 else os.path.abspath(net)
        if p.endswith(".json"):
            if net:
                s["netlist"] = net
            open(p, "w").write(json.dumps(s, indent=1))
        else:
            open(p, "w").write(rs.spec_to_toml(json.dumps(s), net))
        self.log(f"spec saved to {p}")

    def _ins_import(self):
        p = filedialog.askopenfilename(filetypes=[("Reveal Inserter", "*.rvl")])
        if not p:
            return
        try:
            s = json.loads(rs.ins_import(p))
        except Exception as e:
            messagebox.showerror("revealctl", str(e))
            return
        s["core"].pop("signature", None)        # a new setup gets a new signature
        self._ins_set_form(s)
        self.log(f"imported {p}")

    def _ins_check(self, quiet=False):
        if not self.design:
            messagebox.showinfo("revealctl", "load a synthesized design first")
            return None
        r = rs.ins_check(self.impl_var.get(), json.dumps(self._ins_spec()))
        for sev, m in r["problems"]:
            if sev != "info" or not quiet:
                self.log(f"{sev.upper():7} {m}")
        self.log(("Design Rule Check PASSED  " if r["ok"] else "Design Rule Check FAILED  ") + r["summary"])
        self.status.set("DRC passed" if r["ok"] else "DRC failed")
        return r

    def _ins_generate(self):
        r = self._ins_check(quiet=True)
        if not r:
            return
        if not r["ok"]:
            messagebox.showerror("revealctl", "the design rule check failed (see the log)")
            return
        initial = os.path.join(os.path.dirname(os.path.abspath(self.impl_var.get())), "reveal.rvl")
        p = filedialog.asksaveasfilename(defaultextension=".rvl", initialfile="reveal.rvl",
                                         initialdir=os.path.dirname(initial), filetypes=[("Reveal Inserter", "*.rvl")])
        if not p:
            return
        if not all(c.isalnum() or c in "_." for c in os.path.basename(p)):
            self.log("WARNING: Diamond's Inserter refuses file names with characters other than letters, digits, '_'")
        rvl, rvs, _ = rs.ins_make(self.impl_var.get(), json.dumps(self._ins_spec()), p)
        self.last_rvl = rvl
        self.log(f"wrote {rvl}\n      {rvs}\nnext: add the .rvl to the Diamond project (prj_src add) and build")
        if self.ins_diamond.get():
            ldf = rs.find_ldf(self.impl_var.get())
            if not ldf:
                self.log("diamond DRC: no .ldf next to the implementation directory")
                return

            def work():
                res = rs.diamond_drc(rvl, ldf)
                if res is None:
                    self.q.put(("log", "diamond DRC: skipped (diamondc not found)"))
                    return
                ok, lines = res
                for l in lines:
                    self.q.put(("log", "diamond: " + l))
                self.q.put(("status", "Diamond DRC " + ("passed" if ok else "FAILED")))
            self._start(work)

    def _ins_to_analyzer(self):
        if not self.last_rvl:
            messagebox.showinfo("revealctl", "generate the .rvl first")
            return
        rvs = self.last_rvl[:-4] + ".rvs"
        self.load(self.last_rvl, rvs if os.path.exists(rvs) else None)
        self.nb.select(self.trig_tab)

    # ----------------------------------------------------------------------------
    def _pump(self):
        try:
            while True:
                kind, val = self.q.get_nowait()
                if kind == "status":
                    self.status.set(val)
                elif kind == "log":
                    self.log(val)
                elif kind == "idle":
                    self._busy(False)
                elif kind == "call":
                    val()
                elif kind == "data":
                    self.result = val
                    self.log(val[4])
                    self.nb.select(self.wave)
                    self.update_idletasks()
                    self.wave.show(val[1], val[2])
        except queue.Empty:
            pass
        self.after(100, self._pump)


def main(argv=None):
    ap = argparse.ArgumentParser(prog="revealctl.gui")
    ap.add_argument("--rvl")
    ap.add_argument("--rvs")
    ap.add_argument("--impl", help="synthesized design for the Inserter tab (implementation dir)")
    ap.add_argument("--url", default="ftdi://0x0403:0x6010/1")
    ap.add_argument("--freq-mhz", type=float, default=15.0)
    ap.add_argument("--replay", help="offline: replay a recorded Diamond session (trace.log)")
    a = ap.parse_args(argv)
    App(a).mainloop()


if __name__ == "__main__":
    main()
