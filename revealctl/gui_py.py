"""revealctl GUI (pure-Python backend, superseded by gui.py) - a small Tk front end in the spirit of Reveal Analyzer.

    python -m revealctl.gui [--rvl reveal.rvl] [--rvs reveal.rvs] [--replay trace.log]

Trigger tab: TU operators/values, TE expressions/enables, trigger options.
Waveform tab: captured samples (wheel = scroll, Ctrl+wheel / +/- = zoom, click = cursor).
Run / Manual / Stop drive the core like the Analyzer's toolbar; export writes VCD or text.
"""
import argparse
import queue
import threading
import time
import tkinter as tk
import traceback
import types
from tkinter import filedialog, messagebox, ttk

from . import cli, config, vcd
from .jtag import MpsseJtag, ReplayJtag
from .protocol import TRIG_PIPELINE, RevealCore, unroll

OPS = ["==", "!=", ">", ">=", "<", "<=", "rising edge", "falling edge"]


def fmt_value(t):
    """TU value/mask -> text for the entry (hex if the don't-cares are nibble aligned)."""
    if t.op in config.EDGE_OPS or t.serial or t.width < 4:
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
        self.geometry("1150x720")
        self.args = args
        self.core = None
        self.result = None
        self.worker = None
        self.q = queue.Queue()
        self.stop_req = threading.Event()
        self.manual_req = threading.Event()
        self._build()
        if args.rvl:
            self.load(args.rvl, args.rvs)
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

        self.logbox = tk.Text(self, height=6, bg="#f7f7f7", font=("TkFixedFont", 9))
        self.logbox.pack(side="bottom", fill="x", padx=4, pady=(0, 4))
        self.nb = ttk.Notebook(self)
        self.nb.pack(fill="both", expand=True, padx=4, pady=4)
        self.trig_tab = ttk.Frame(self.nb, padding=6)
        self.wave = Waveform(self.nb)
        self.nb.add(self.trig_tab, text="LA Trigger")
        self.nb.add(self.wave, text="LA Waveform")

    def _open(self):
        p = filedialog.askopenfilename(filetypes=[("Reveal Inserter", "*.rvl"), ("all", "*")])
        if p:
            rvs = p[:-4] + ".rvs"
            import os
            self.load(p, rvs if os.path.exists(rvs) else None)

    def log(self, msg):
        self.logbox.insert("end", msg.rstrip() + "\n")
        self.logbox.see("end")

    # -- trigger form -----------------------------------------------------------
    def load(self, rvl, rvs=None):
        try:
            core = config.load_rvl(rvl)
            settings = config.load_rvs(rvs, core) if rvs else config.Settings()
        except Exception as e:
            messagebox.showerror("revealctl", f"cannot load: {e}")
            return
        self.core, self.rvl_var_val = core, rvl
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
            op = tk.StringVar(value=config.OP_NAMES[t.op])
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

    def _namespace(self):
        """Form -> the option object cli.setup_trigger() understands."""
        a = types.SimpleNamespace(rvs=None, op=[], tu=[], te=[], te_off=[], and_all=False, or_all=False,
                                  final_count=None, samples=None, triggers=None, pos=None)
        for t, op, val in self.tu_w:
            if not t.serial:
                a.op.append(f"{t.name}={op.get()}")
            a.tu.append(f"{t.name}={val.get().strip() or '0'}")
        for t, en, ex in self.te_w:
            if en.get():
                a.te.append(f"{t.name}={ex.get()}")
            else:
                a.te_off.append(t.name)
        a.and_all = self.and_all.get() == "AND All"
        a.or_all = not a.and_all
        a.final_count = int(self.final_n.get()) if self.final_on.get() else 0
        if self.core.capture_mode:
            a.samples = int(self.samples.get())
            a.triggers = int(self.triggers.get() or 1)
        a.pos = self.pos.get().strip() or "pre"
        return a

    # -- actions ----------------------------------------------------------------
    def _jtag(self):
        if self.args.replay:
            return ReplayJtag(self.args.replay)
        return MpsseJtag(self.args.url, frequency=self.args.freq_mhz * 1e6)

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
            j = self._jtag()
            try:
                core = config.load_rvl(rvl)
                sig, por = RevealCore(j).connect(por=core.por)
                ok = sig == core.signature
                self.q.put(("log", f"signature chip=0x{sig:08x} rvl=0x{core.signature:08x} "
                                   f"{'OK' if ok else 'MISMATCH'}" + (f", POR status {por}" if por else "")))
                self.q.put(("status", "core OK" if ok else "signature MISMATCH"))
            finally:
                j.close()
        self._start(work)

    def run(self):
        if not self.core:
            return
        rvl = self.rvl_var.get()
        try:
            core = config.load_rvl(rvl)
            s, steps, pos = cli.setup_trigger(self._namespace(), core)
            timeout = float(self.timeout.get()) if self.timeout.get().strip() else None
            clk = float(self.clk.get())
        except Exception as e:
            messagebox.showerror("revealctl", str(e))
            return
        ts_time = self.ts_time.get()
        for t, st in zip(core.tes, steps):
            if st:
                self.log(f"{t.name}: {' '.join(map(repr, st))}")

        def work():
            j = self._jtag()
            try:
                rc = RevealCore(j)
                self.q.put(("status", "connecting"))
                sig, _ = rc.connect(por=core.por)
                if sig != core.signature:
                    raise RuntimeError(f"signature mismatch: chip 0x{sig:08x}, rvl 0x{core.signature:08x}")
                pre = pos + TRIG_PIPELINE
                rc.configure(core, steps, s, pre, s.samples - 1 - pre)
                rc.arm()
                self.q.put(("status", "armed - waiting for trigger"))
                t0 = time.monotonic()

                def manual():
                    if self.manual_req.is_set():
                        self.manual_req.clear()
                        return True
                    return False

                def on_poll(s0, s3, s4):
                    self.q.put(("status", f"running {time.monotonic() - t0:.0f}s - "
                                          f"{s4}/{s.triggers} trigger(s)"))
                how = rc.wait(triggers=s.triggers, segments=core.depth // s.samples, timeout=timeout,
                              interval=0 if self.args.replay else 0.3, on_poll=on_poll,
                              stop_flag=self.stop_req.is_set, manual_flag=manual)
                if how in ("timeout", "aborted"):
                    if how == "timeout":
                        rc.stop()
                    self.q.put(("status", "no trigger" + (" (timeout)" if how == "timeout" else " (stopped)")))
                    return
                self.q.put(("status", "reading trace buffer"))
                raw, pre_rd, segs = rc.readout(core, core.sample_width, s.samples, s.triggers,
                                               how="done" if how == "done" else "stop")
                seg_samples = unroll(raw, s.samples, pre_rd, s.samples - 1 - pre_rd, segs)
                sigs, rows = cli.decode(core, seg_samples, ts_time)
                short = [k for k, (smp, _) in enumerate(seg_samples) if len(smp) < s.samples]
                note = f"{len(segs)} trigger(s) x {s.samples} samples, trigger at {pre_rd - TRIG_PIPELINE}"
                if short:
                    note += f"; trigger(s) {short} came before the pre-trigger buffer was filled"
                self.q.put(("data", (core, sigs, rows, clk, note)))
                self.q.put(("status", "captured: " + note))
                if isinstance(j, ReplayJtag):
                    self.q.put(("log", f"replay: {j.checked} JTAG operations matched the recording"))
            finally:
                j.close()
        self._start(work)

    def export(self, kind):
        if not self.result:
            messagebox.showinfo("revealctl", "nothing captured yet")
            return
        core, sigs, rows, clk, note = self.result
        p = filedialog.asksaveasfilename(defaultextension="." + kind,
                                         filetypes=[("VCD", "*.vcd")] if kind == "vcd" else [("text", "*.txt")])
        if not p:
            return
        if kind == "vcd":
            vcd.write(p, sigs, rows, clk, note=f"core {core.name}: {note}")
        else:
            vcd.write_txt(p, sigs, rows)
        self.log(f"exported {p}")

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
    ap.add_argument("--url", default="ftdi://0x0403:0x6010/1")
    ap.add_argument("--freq-mhz", type=float, default=15.0)
    ap.add_argument("--replay", help="offline: replay a recorded Diamond session (trace.log)")
    a = ap.parse_args(argv)
    App(a).mainloop()


if __name__ == "__main__":
    main()
