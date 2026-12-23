"""Reveal logic-analyzer protocol over ECP5 JTAG (docs/protocol.md).

ER2 word (36 bits): [35] odd parity, [34] 1=read, [31:28] space, [27:16] addr, [15:0] data.
Every sequence mirrors what Diamond 3.14's Reveal Analyzer sends,
including the ER1 hub select (0x16) and the IR 0x00 "reselects",
so that a recorded Diamond session can be replayed scan-for-scan.
"""
import time

from .config import EDGE_OPS, MASK_OPS, OP_SERIAL

IR_ER1 = 0x32
IR_ER2 = 0x38
IR_NULL = 0x00
ER1_BITS = 21
ER1_HUB_SELECT = 0x16          # observed with 1 core
READ_CLOCKS = 6                # TCKs in Run-Test-Idle between read request and readback
TRIG_PIPELINE = 5              # 3:001 = samples before the trigger + 5
MIN_POST = 1                   # 3:002 = 0 makes the core capture one extra buffer
MAGIC = 0xA5A5                 # RD 3:009
# Pause after every register write. Back-to-back writes occasionally do not reach the
# core's sample-clock domain intact: on hardware 3/40 sequence captures triggered falsely
# without a gap, 0/40 with 1 ms (Diamond, which is slow anyway: 0/20). Override with
# REVEALCTL_WRITE_GAP=<seconds> (e.g. more for very slow sample clocks).
WRITE_GAP = float(__import__("os").environ.get("REVEALCTL_WRITE_GAP", "0.001"))

# 3:000 control (write) / status (read)
CTL_ARM, CTL_STOP, CTL_ACK, CTL_MANUAL = 0x1, 0x2, 0x4, 0xB
ST_RUNNING, ST_DONE = 3, 5


class ProtocolError(Exception):
    pass


def er2_word(read, space, addr, data=0):
    v = (int(read) << 34) | ((space & 0xF) << 28) | ((addr & 0xFFF) << 16) | (data & 0xFFFF)
    if bin(v).count("1") % 2 == 0:
        v |= 1 << 35
    return v


def state_bits(max_seq):
    return (max_seq - 1).bit_length()


def te_tables(core, steps_per_te, n_tus):
    """Concatenated trigger-expression memories, TE1 in the low bits.
    TE entry (tus << sbits) | s  =  sequence step s evaluated for TU-match vector tus."""
    out, shift = 0, 0
    for te, steps in zip(core.tes, steps_per_te):
        sb = state_bits(te.max_seq)
        size = 1 << (n_tus + sb)
        if steps:
            for tus in range(1 << n_tus):
                for s, st in enumerate(steps):
                    if st.fn(tus):
                        out |= 1 << (shift + (tus << sb) + s)
        shift += size
    return out, shift


def te_registers(te, steps):
    """(last state, NEXT flags, consecutive flags, [count-1 per level]) for one TE."""
    counts = [0] * te.max_seq
    if not steps:
        return 0, 0, 0, counts
    nxt = cons = 0
    for lvl, st in enumerate(steps):
        counts[lvl] = st.count - 1
        if st.consecutive:
            cons |= 1 << lvl
        if st.link == "NEXT":
            nxt |= 1 << (lvl - 1)
    return len(steps) - 1, nxt, cons, counts


class RevealCore:
    def __init__(self, jtag, log=None):
        self.j = jtag
        self.log = log or (lambda *_: None)

    # -- JTAG level -------------------------------------------------------------
    def ir(self, v):
        self.j.scan(True, 8, v)

    def er1(self, v=ER1_HUB_SELECT):
        self.ir(IR_ER1)
        self.j.scan(False, ER1_BITS, v)
        self.ir(IR_ER2)

    def reselect(self):
        self.ir(IR_NULL)
        self.ir(IR_ER2)

    # -- ER2 register access ----------------------------------------------------
    def wr(self, space, addr, data, idle=2):
        self.log(f"WR {space:x}:{addr:03x} {data:04x}")
        self.j.scan(False, 36, er2_word(False, space, addr, data), idle=idle)
        if WRITE_GAP:
            self.j.delay(WRITE_GAP)

    def rd(self, space, addr):
        w = er2_word(True, space, addr)
        self.j.scan(False, 36, w)
        self.j.clocks(READ_CLOCKS)
        self.j.delay(0.001)
        r = self.j.scan(False, 36, w, read=True)
        if bin(r).count("1") % 2 == 0:
            raise ProtocolError(f"parity error reading {space:x}:{addr:03x}: {r:09x}")
        if (r >> 16) & 0x3FFFF != (w >> 16) & 0x3FFFF:
            raise ProtocolError(f"bad echo reading {space:x}:{addr:03x}: {r:09x} (sent {w:09x})")
        d = r & 0xFFFF
        self.log(f"RD {space:x}:{addr:03x} -> {d:04x}")
        return d

    # -- session phases (order as observed from Diamond) ------------------------
    def connect(self, por=False):
        """Reset TAP, select the core, read magic + signature.
        Returns (signature, por_status): por_status is the 3:000 status of a POR core that
        armed itself at power-up (3 running / 5 done), else None."""
        self.j.reset()
        self.er1()
        self.reselect()
        self.reselect()
        self.rd(2, 0x000)
        self.reselect()
        self.wr(2, 0x000, 0)
        st = self.rd(3, 0x000)
        if por and st in (ST_RUNNING, ST_DONE):
            lo = self.rd(3, 0x007)
            hi = self.rd(3, 0x008)
            return (hi << 16) | lo, st
        if por:
            self.rd(3, 0x000)
        self.wr(3, 0x000, 0)
        magic = self.rd(3, 0x009)
        lo = self.rd(3, 0x007)
        hi = self.rd(3, 0x008)
        if magic != MAGIC:
            raise ProtocolError(f"no Reveal core answered (3:009 = {magic:04x}, expected {MAGIC:04x})")
        return (hi << 16) | lo, None

    def configure(self, core, steps_per_te, settings, pre, post):
        """steps_per_te: parsed sequence per TE (empty list = TE disabled)."""
        for t in core.tus:
            base = (t.id - 1) * 0x100
            words = (t.width + 15) // 16
            if t.op != OP_SERIAL:
                self.wr(0, base, t.op)
            # edge operators: the value selects the watched bits; the core takes "ignore" bits
            emask = ((1 << t.width) - 1) & ~t.value if t.op in EDGE_OPS else t.mask
            for k in range(words):
                if t.op not in EDGE_OPS:
                    self.wr(0, base + 0x10 + k, (t.value >> (16 * k)) & 0xFFFF)
                if t.op in MASK_OPS or t.op in EDGE_OPS:
                    self.wr(0, base + 0x20 + k, (emask >> (16 * k)) & 0xFFFF)
        for i, (te, steps) in enumerate(zip(core.tes, steps_per_te)):
            base = i * 0x100
            last, nxt, cons, counts = te_registers(te, steps)
            self.wr(1, base + 0x000, last)
            self.wr(1, base + 0x004, nxt)
            self.wr(1, base + 0x003, cons)
            for lvl, c in enumerate(counts):
                self.wr(1, base + 0x010 + lvl, c)
        self.rd(1, 0x005)
        self.wr(1, 0x002, 0)
        self.wr(1, 0x001, 0, idle=1)       # Lattice goes straight on into the table scan
        table, nbits = te_tables(core, steps_per_te, len(core.tus))
        self.log(f"TE tables {nbits}b = {table:x}")
        self.j.scan(False, nbits, table)
        self.rd(1, 0x005)
        if core.event_cnt and settings.final_count:
            self.wr(2, 0x001, settings.final_count - 1)
        self.wr(2, 0x002, sum(1 << i for i, s in enumerate(steps_per_te) if s))
        v = self.rd(2, 0x000)
        self.wr(2, 0x000, (v & ~1) | int(settings.and_all))
        if core.capture_mode:
            self.wr(3, 0x005, core.depth // (settings.samples or core.depth) - 1)
        self.wr(3, 0x001, pre)
        self.wr(3, 0x002, post)

    def arm(self):
        self.er1()
        self.reselect()
        self.wr(3, 0x000, CTL_ARM)

    def manual_trigger(self):
        self.wr(3, 0x000, CTL_MANUAL)

    def stop(self):
        self.wr(3, 0x000, CTL_STOP)

    def poll(self, manual=False):
        """One status poll. Returns (status 3:000, triggers seen 3:003, triggers done 3:004).
        manual: issue a manual trigger inside the poll, where Diamond does."""
        self.er1()
        s0 = self.rd(3, 0x000)
        if manual:
            s0 = self.rd(3, 0x000)
            self.manual_trigger()
        self.reselect()
        s3 = self.rd(3, 0x003)
        self.reselect()
        s4 = self.rd(3, 0x004)
        return s0, s3, s4

    def wait(self, triggers=1, segments=1, timeout=None, interval=0.5, on_poll=None, manual_at=None,
             stop_flag=None, manual_flag=None):
        """Poll until the capture is complete. Returns "done" (core finished), "count"
        (a multiple-trigger capture has the requested number of triggers), "stopped" (user
        stop after at least one trigger), "aborted" (user stop, nothing captured) or "timeout"."""
        t0 = time.monotonic()
        period = max(manual_at or 0, 0.5)
        while True:
            el = time.monotonic() - t0
            fire = False
            if manual_at is not None:
                if getattr(self.j, "next_is_write", None):     # replay: follow the recording
                    fire = self.j.next_is_write(er2_word(False, 3, 0, CTL_MANUAL), skip_reads=2)
                else:
                    fire = el >= manual_at
                if fire:
                    manual_at = el + period        # Diamond allows one manual trigger per segment
            if manual_flag and manual_flag():       # e.g. a GUI button
                fire = True
            s0, s3, s4 = self.poll(manual=fire)
            if on_poll:
                on_poll(s0, s3, s4)
            if s0 == ST_DONE or s4 >= segments:     # every segment of the buffer filled
                return "done"
            if s4 >= triggers:                       # enough triggers: Diamond stops the core
                return "count"
            if stop_flag and stop_flag():
                if s4:
                    return "stopped"
                self.stop()
                return "aborted"
            if timeout is not None and el > timeout:
                return "timeout"
            self.j.delay(interval)

    def readout(self, core, width, samples, triggers, how="done"):
        """Returns (raw samples, pre 3:001, [(filled 3:100, pointer 3:20k)] per segment)."""
        if how == "done":
            self.rd(3, 0x000)
            self.rd(3, 0x000)
            self.wr(3, 0x000, CTL_ACK)
            self.reselect()
            self.rd(3, 0x000)
            self.reselect()
            self.wr(3, 0x000, CTL_ACK)
            self.reselect()
        else:                       # stop the still-running core, keep what it has
            self.rd(3, 0x000)
            self.reselect()
            st = self.rd(3, 0x000)
            self.reselect()
            self.wr(3, 0x000, CTL_ACK if st == ST_DONE else CTL_STOP)
            self.reselect()
        self.rd(3, 0x003)
        ndone = self.rd(3, 0x004)
        self.rd(3, 0x006)
        self.rd(3, 0x005)
        self.rd(3, 0x00A)
        self.reselect()
        nseg = min(triggers, ndone) if core.capture_mode else 1
        nseg = max(nseg, 1)
        n = samples * nseg
        self.wr(8, 0x000, 0)
        bulk = self.j.scan(False, n * width, 0, read=True)
        self.rd(3, 0x00A)
        self.rd(3, 0x00A)
        pre = self.rd(3, 0x001)
        self.rd(3, 0x002)
        segs = []
        for k in range(nseg):
            full = self.rd(3, 0x100)
            ptr = self.rd(3, 0x200 + k)
            segs.append((full, ptr))
        mask = (1 << width) - 1
        raw = [(bulk >> (s * width)) & mask for s in range(n)]
        return raw, pre, segs


def unroll(raw, samples, pre, post, segs):
    """Ring-buffer segments -> [(chronological samples, trigger index)], one per trigger.
    Segment k's sample at index `pre` sits at buffer address 3:20k. If the segment was not
    filled before the trigger (3:100 bit k = 0) only addresses base..3:20k+post are valid
    (Diamond shows just those)."""
    out = []
    for k, (full, ptr) in enumerate(segs):
        seg = raw[k * samples:(k + 1) * samples]
        if (full >> k) & 1:
            start = (ptr - pre) % samples
            out.append((seg[start:] + seg[:start], pre - TRIG_PIPELINE))
        else:
            p = ptr % samples
            out.append((seg[:min(samples, p + post + 1)], p - TRIG_PIPELINE))
    return out
