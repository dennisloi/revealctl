"""JTAG backends for revealctl.

All backends implement the same small interface, used by protocol.py:

    reset()                     -> Test-Logic-Reset, then Run-Test-Idle
    scan(ir, nbits, tdi, read)  -> shift IR or DR from/to Run-Test-Idle, return TDO int or None
    clocks(n)                   -> n TCK pulses in Run-Test-Idle
    delay(s)                    -> wait
    close()

Bit order everywhere: int bit 0 = first bit shifted (TDI and TDO), which is
also the order in recorded sessions (FTDI byte 0 bit 0 first).
"""
import time


class JtagError(Exception):
    pass


# ----------------------------------------------------------------------------
# FT2232H MPSSE (pyftdi)
# ----------------------------------------------------------------------------
class MpsseJtag:
    """JTAG on FTDI MPSSE: ADBUS0=TCK, 1=TDI, 2=TDO(in), 3=TMS, 4..7 driven high
    (same pin state Lattice's driver sets: SetTCKTDITMSPins(0xf0))."""

    DIRECTION = 0xFB   # all outputs except TDO
    INITIAL = 0xF8     # TMS=1, ADBUS4..7 high

    def __init__(self, url="ftdi://0x0403:0x6010/1", frequency=15e6):
        try:
            from pyftdi.ftdi import Ftdi
            from pyftdi.usbtools import UsbTools
        except ImportError as e:  # pragma: no cover
            raise JtagError("pyftdi not installed (use the project .venv)") from e
        self._Ftdi = Ftdi
        # pyftdi caches the USB device list per process: after the cable was unplugged and
        # plugged back in (e.g. while the GUI is open) the cached entry is stale. Rescan on
        # every open, and retry briefly: right after plug-in udev may not have applied its
        # permissions yet.
        last = None
        for attempt in range(8):
            UsbTools.flush_cache()
            self.ftdi = Ftdi()
            try:
                self.freq = self.ftdi.open_mpsse_from_url(
                    url, direction=self.DIRECTION, initial=self.INITIAL,
                    frequency=frequency, latency=1)
                return
            except Exception as e:
                last = e
                try:
                    self.ftdi.close()
                except Exception:
                    pass
                time.sleep(0.25)
        try:
            UsbTools.flush_cache()
            found = [f"ftdi://0x{d.vid:04x}:0x{d.pid:04x}/1 ({d.description or '?'})"
                     for d, _ in Ftdi.list_devices()]
        except Exception:
            found = []
        raise JtagError(
            f"cannot open {url}: {last}\n"
            f"  FTDI devices visible: {', '.join(found) or 'none'}\n"
            "  - is the cable plugged in, and does your user have access to it (udev rule)?\n"
            "  - is another program (openFPGALoader, Diamond) using it right now?") from last

    # -- raw MPSSE helpers ----------------------------------------------------
    def _xfer(self, cmd, nread):
        if nread:
            cmd = cmd + bytes([self._Ftdi.SEND_IMMEDIATE])
        self.ftdi.write_data(cmd)
        if not nread:
            return b""
        buf = bytearray()
        deadline = time.monotonic() + 2.0
        while len(buf) < nread:
            buf += self.ftdi.read_data_bytes(nread - len(buf), attempt=4)
            if time.monotonic() > deadline:
                raise JtagError(f"MPSSE read timeout ({len(buf)}/{nread} bytes)")
        return bytes(buf)

    @staticmethod
    def _tms(bits, count, tdi=0, read=False):
        assert 1 <= count <= 7
        return bytes([0x6B if read else 0x4B, count - 1, (bits & 0x7F) | (tdi << 7)])

    # -- interface ------------------------------------------------------------
    def reset(self):
        # 5x TMS=1 -> Test-Logic-Reset, then TMS=0 -> Run-Test-Idle
        self._xfer(self._tms(0x1F, 5) + self._tms(0x00, 1), 0)

    def scan(self, ir, nbits, tdi=0, read=False, idle=2):
        """idle: TCK cycles spent in Run-Test-Idle after Update (Lattice: 2, but 1 right
        before the trigger-table scan)."""
        if nbits < 1:
            raise JtagError("empty scan")
        cmd = bytearray()
        # Same TAP path as Lattice's FTCJTAG: Run-Test-Idle -> Capture -> Exit1 -> Pause
        # -> Exit2 -> Shift. IR: 1,1,0,1,0,1,0   DR: 1,0,1,0,1,0   (TMS, LSB first)
        cmd += self._tms(0b0101011, 7) if ir else self._tms(0b010101, 6)
        n = nbits - 1                       # last bit goes out with TMS=1
        nbytes, nrem = divmod(n, 8)
        data = tdi.to_bytes((nbits + 7) // 8 + 1, "little")
        nread = 0
        off = 0
        while nbytes - off > 0:             # whole bytes, LSB first, -ve edge out
            chunk = min(nbytes - off, 65536)
            cmd += bytes([0x39 if read else 0x19, (chunk - 1) & 0xFF, (chunk - 1) >> 8])
            cmd += data[off:off + chunk]
            off += chunk
            nread += chunk if read else 0
        if nrem:
            cmd += bytes([0x3B if read else 0x1B, nrem - 1, data[nbytes]])
            nread += 1 if read else 0
        last = (tdi >> (nbits - 1)) & 1
        cmd += self._tms(0b1, 1, tdi=last, read=read)   # -> Exit1
        nread += 1 if read else 0
        # Exit1 -> Pause -> Exit2 -> Update -> Run-Test-Idle -> Run-Test-Idle: the core needs
        # TCK edges in Run-Test-Idle after Update for a write to take effect (Lattice gives 2;
        # with only 1, register writes were occasionally lost on hardware)
        cmd += self._tms(0b00110, 5) if idle == 2 else self._tms(0b0110, 4)
        resp = self._xfer(bytes(cmd), nread)
        if not read:
            return None
        v = int.from_bytes(resp[:nbytes], "little")
        p = nbytes
        if nrem:
            v |= (resp[p] >> (8 - nrem)) << (8 * nbytes)
            p += 1
        v |= ((resp[p] >> 7) & 1) << (nbits - 1)
        return v

    def clocks(self, n):
        while n > 0:
            k = min(n, 8)
            self._xfer(bytes([0x8E, k - 1]), 0)
            n -= k

    def delay(self, s):
        time.sleep(s)

    def close(self):
        try:
            self.ftdi.close()
        except Exception:
            pass
        try:
            from pyftdi.usbtools import UsbTools
            UsbTools.flush_cache()
        except Exception:
            pass


# ----------------------------------------------------------------------------
# Replay of a recorded session (offline verification)
# ----------------------------------------------------------------------------
class ReplayMismatch(JtagError):
    pass


class ReplayJtag:
    """Checks every scan/clock against a recorded Lattice session (trace.log)
    and answers reads with the recorded TDO. TAP moves are not compared (our
    paths differ from Lattice's but pass through the same Capture/Shift/Update)."""

    def __init__(self, trace_path):
        self.events = []
        with open(trace_path, errors="replace") as f:
            for line in f:
                p = line.split()
                if len(p) < 4:
                    continue
                ev = p[3]
                kv = dict(x.split("=", 1) for x in p[4:] if "=" in x)
                if ev.startswith("SCAN_"):
                    bits = int(kv["bits"])
                    self.events.append(dict(
                        kind="scan", ir=kv["reg"] == "IR", bits=bits,
                        read="tdo" in kv and ev != "SCAN_W",
                        tdi=self._val(kv.get("tdi"), bits), tdo=self._val(kv.get("tdo"), bits)))
                elif ev == "CLOCKS":
                    self.events.append(dict(kind="clocks", n=int(kv["n"])))
        self.pos = 0
        self.checked = 0

    @staticmethod
    def _val(h, bits):
        if not h or h == "-":
            return None
        return int.from_bytes(bytes.fromhex(h), "little") & ((1 << bits) - 1)

    def _next(self, what):
        if self.pos >= len(self.events):
            raise ReplayMismatch(f"#{self.pos}: tool did {what}, recording has ended")
        e = self.events[self.pos]
        self.pos += 1
        return e

    def reset(self):
        pass

    def scan(self, ir, nbits, tdi=0, read=False, idle=2):
        what = f"{'IR' if ir else 'DR'} {nbits}b tdi={tdi:x} read={read}"
        e = self._next(what)
        exp = (f"{'IR' if e.get('ir') else 'DR'} {e.get('bits')}b "
               f"tdi={e.get('tdi') or 0:x} read={e.get('read')}") if e["kind"] == "scan" else f"CLOCKS {e['n']}"
        if (e["kind"] != "scan" or e["ir"] != ir or e["bits"] != nbits
                or (e["tdi"] or 0) != tdi or e["read"] != read):
            raise ReplayMismatch(f"#{self.pos - 1}: tool: {what}\n{'':>{len(str(self.pos)) + 3}}rec:  {exp}")
        self.checked += 1
        return e["tdo"] if read else None

    def clocks(self, n):
        e = self._next(f"CLOCKS {n}")
        if e["kind"] != "clocks" or e["n"] != n:
            raise ReplayMismatch(f"#{self.pos - 1}: tool: CLOCKS {n}, rec: {e}")
        self.checked += 1

    def delay(self, s):
        pass

    def close(self):
        pass

    def next_is_write(self, word, skip_reads=0):
        """Replay helper: is the next recorded ER2 write (after IR selects and
        `skip_reads` register reads) this word?"""
        reads = 0
        for e in self.events[self.pos:]:
            if e["kind"] == "clocks" or (e["kind"] == "scan" and (e["ir"] or e["bits"] == 21)):
                continue
            if e["bits"] == 36 and (e["tdi"] >> 34) & 1:     # read request or readback
                reads += 0.5
                if reads <= skip_reads:
                    continue
                return False
            return e["bits"] == 36 and e["tdi"] == word
        return False

    def remaining(self):
        return len(self.events) - self.pos
