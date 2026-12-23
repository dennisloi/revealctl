//! JTAG backends.
//!
//! Bit order everywhere: integer bit 0 = first bit shifted (TDI and TDO), which is also
//! the order in recorded sessions (FTDI byte 0 bit 0 first).

use std::time::{Duration, Instant};

use num_bigint::BigUint;
use num_traits::ToPrimitive;

use crate::error::{Error, Result};

pub trait Jtag: Send {
    /// Test-Logic-Reset, then Run-Test-Idle
    fn reset(&mut self) -> Result<()>;
    /// shift IR or DR from/to Run-Test-Idle; returns TDO when `read`.
    /// idle: TCK cycles in Run-Test-Idle after Update (Lattice: 2, 1 before the table scan)
    fn scan(&mut self, ir: bool, nbits: usize, tdi: &BigUint, read: bool, idle: u8) -> Result<Option<BigUint>>;
    /// n TCK pulses in Run-Test-Idle
    fn clocks(&mut self, n: usize) -> Result<()>;
    fn delay(&mut self, s: f64);
    fn close(&mut self) {}
    /// Replay only: is the next recorded ER2 write (after IR selects and `skip_reads`
    /// register reads) this word? None for real hardware.
    fn next_is_write(&self, _word: &BigUint, _skip_reads: usize) -> Option<bool> {
        None
    }
    /// Replay only: (operations checked, events left over)
    fn replay_stats(&self) -> Option<(usize, usize)> {
        None
    }
}

// ----------------------------------------------------------------------------
// FT2232H MPSSE over libusb (rusb)
// ----------------------------------------------------------------------------

const SIO_RESET: u8 = 0;
const SIO_SET_LATENCY: u8 = 9;
const SIO_SET_BITMODE: u8 = 0x0B;
const BITMODE_RESET: u16 = 0x00;
const BITMODE_MPSSE: u16 = 0x02;
const SEND_IMMEDIATE: u8 = 0x87;
const USB_TIMEOUT: Duration = Duration::from_millis(2000);
/// keep every read burst well below the FT2232H's 4 KB RX FIFO
const READ_CHUNK: usize = 2048;

/// JTAG on FTDI MPSSE: ADBUS0=TCK, 1=TDI, 2=TDO(in), 3=TMS, 4..7 driven high (the pin state
/// Lattice's driver sets: SetTCKTDITMSPins(0xf0)).
pub struct MpsseJtag {
    h: rusb::DeviceHandle<rusb::GlobalContext>,
    iface: u8,
    index: u16,
    ep_in: u8,
    ep_out: u8,
    packet: usize,
    pending: Vec<u8>,
    pub freq: f64,
}

const DIRECTION: u8 = 0xFB; // all outputs except TDO
const INITIAL: u8 = 0xF8; // TMS=1, ADBUS4..7 high

/// "ftdi://0x0403:0x6010[:SERIAL]/1" -> (vid, pid, serial, interface 1..)
pub fn parse_url(url: &str) -> Result<(u16, u16, Option<String>, u8)> {
    let bad = || Error::Jtag(format!("bad cable URL '{url}' (expected ftdi://0xVID:0xPID[:SERIAL]/IFACE)"));
    let rest = url.strip_prefix("ftdi://").ok_or_else(bad)?;
    let (dev, iface) = rest.split_once('/').unwrap_or((rest, "1"));
    let (v, p) = dev.split_once(':').ok_or_else(bad)?;
    let (p, serial) = match p.split_once(':') {
        Some((p, s)) if !s.is_empty() => (p, Some(s.to_string())),
        Some(_) => return Err(bad()),
        None => (p, None),
    };
    let num = |s: &str| u16::from_str_radix(s.trim_start_matches("0x"), 16).map_err(|_| bad());
    let iface: u8 = iface.trim_end_matches('/').parse().unwrap_or(1);
    Ok((num(v)?, num(p)?, serial, iface.max(1)))
}

/// USB serial number, None if the device has none or cannot be opened.
fn serial_of(d: &rusb::Device<rusb::GlobalContext>) -> Option<String> {
    let desc = d.device_descriptor().ok()?;
    d.open().ok()?.read_serial_number_string_ascii(&desc).ok()
}

pub fn list_ftdi() -> Vec<String> {
    let mut out = vec![];
    if let Ok(devs) = rusb::devices() {
        for d in devs.iter() {
            if let Ok(desc) = d.device_descriptor() {
                if desc.vendor_id() == 0x0403 {
                    let serial = serial_of(&d).map(|s| format!(":{s}")).unwrap_or_default();
                    out.push(format!("ftdi://0x{:04x}:0x{:04x}{serial}/1 (bus {} dev {})", desc.vendor_id(),
                                     desc.product_id(), d.bus_number(), d.address()));
                }
            }
        }
    }
    out
}

impl MpsseJtag {
    pub fn open(url: &str, frequency: f64) -> Result<Self> {
        let (vid, pid, serial, iface_no) = parse_url(url)?;
        // right after plug-in udev may not have applied its permissions yet: retry briefly
        let mut last = String::from("no device");
        for _ in 0..8 {
            match Self::try_open(vid, pid, serial.as_deref(), iface_no, frequency) {
                Ok(j) => return Ok(j),
                Err(e) => last = e.to_string(),
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        let found = list_ftdi();
        Err(Error::Jtag(format!(
            "cannot open {url}: {last}\n  FTDI devices visible: {}\n  - is the cable plugged in, and does your user have access to it (udev rule)?\n  - is another program (openFPGALoader, Diamond) using it right now?",
            if found.is_empty() { "none".to_string() } else { found.join(", ") }
        )))
    }

    fn try_open(vid: u16, pid: u16, serial: Option<&str>, iface_no: u8, frequency: f64) -> Result<Self> {
        let usb = |e: rusb::Error| Error::Jtag(e.to_string());
        let dev = rusb::devices()
            .map_err(usb)?
            .iter()
            .filter(|d| d.device_descriptor().map(|x| x.vendor_id() == vid && x.product_id() == pid).unwrap_or(false))
            .find(|d| serial.is_none_or(|s| serial_of(d).as_deref() == Some(s)))
            .ok_or_else(|| {
                let with = serial.map(|s| format!(" with serial {s}")).unwrap_or_default();
                Error::Jtag(format!("no USB device {vid:04x}:{pid:04x}{with}"))
            })?;
        let iface = iface_no - 1;
        let cfg = dev.active_config_descriptor().map_err(usb)?;
        let intf = cfg.interfaces().nth(iface as usize).ok_or_else(|| Error::Jtag("no such interface".into()))?;
        let alt = intf.descriptors().next().ok_or_else(|| Error::Jtag("no interface descriptor".into()))?;
        let (mut ep_in, mut ep_out, mut packet) = (0x81, 0x02, 512usize);
        for ep in alt.endpoint_descriptors() {
            if ep.direction() == rusb::Direction::In {
                ep_in = ep.address();
                packet = ep.max_packet_size() as usize;
            } else {
                ep_out = ep.address();
            }
        }
        let h = dev.open().map_err(usb)?;
        // the kernel's ftdi_sio may own interface A: detach it while we run (re-attached
        // automatically when the interface is released)
        let _ = h.set_auto_detach_kernel_driver(true);
        h.claim_interface(iface).map_err(usb)?;
        let mut j = MpsseJtag { h, iface, index: iface_no as u16, ep_in, ep_out, packet, pending: vec![], freq: 0.0 };
        j.ctrl(SIO_RESET, 0)?;
        j.ctrl(SIO_SET_LATENCY, 1)?;
        j.ctrl(SIO_SET_BITMODE, (BITMODE_RESET << 8) | DIRECTION as u16)?;
        j.ctrl(SIO_SET_BITMODE, (BITMODE_MPSSE << 8) | DIRECTION as u16)?;
        j.ctrl(SIO_RESET, 1)?; // purge RX
        j.ctrl(SIO_RESET, 2)?; // purge TX
        j.drain();
        // MPSSE sync: a bad opcode must be answered with 0xFA <opcode>
        let r = j.xfer(&[0xAA, SEND_IMMEDIATE], 2)?;
        if r != [0xFA, 0xAA] {
            return Err(Error::Jtag(format!("MPSSE did not synchronise (got {r:02x?})")));
        }
        // 60 MHz base clock (no /5), no adaptive / 3-phase clocking, loopback off
        let div = ((60e6 / (2.0 * frequency)).ceil() as i64 - 1).clamp(0, 0xFFFF) as u16;
        j.freq = 60e6 / (2.0 * (div as f64 + 1.0));
        j.xfer(&[0x8A, 0x97, 0x8D, 0x85, 0x86, (div & 0xFF) as u8, (div >> 8) as u8, 0x80, INITIAL, DIRECTION], 0)?;
        Ok(j)
    }

    fn ctrl(&mut self, req: u8, value: u16) -> Result<()> {
        self.h
            .write_control(0x40, req, value, self.index, &[], USB_TIMEOUT)
            .map_err(|e| Error::Jtag(format!("FTDI control request {req}: {e}")))?;
        Ok(())
    }

    fn drain(&mut self) {
        let mut buf = vec![0u8; self.packet * 8];
        for _ in 0..4 {
            match self.h.read_bulk(self.ep_in, &mut buf, Duration::from_millis(20)) {
                Ok(n) if n > 2 => continue,
                _ => break,
            }
        }
        self.pending.clear();
    }

    fn write(&mut self, cmd: &[u8]) -> Result<()> {
        let mut off = 0;
        while off < cmd.len() {
            let n = self
                .h
                .write_bulk(self.ep_out, &cmd[off..(off + 4096).min(cmd.len())], USB_TIMEOUT)
                .map_err(|e| Error::Jtag(format!("USB write: {e}")))?;
            off += n;
        }
        Ok(())
    }

    /// read exactly n payload bytes (every USB packet starts with 2 modem-status bytes)
    fn read(&mut self, n: usize) -> Result<Vec<u8>> {
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut buf = vec![0u8; self.packet * 16];
        while self.pending.len() < n {
            let got = self.h.read_bulk(self.ep_in, &mut buf, Duration::from_millis(200));
            match got {
                Ok(k) => {
                    for pkt in buf[..k].chunks(self.packet) {
                        if pkt.len() > 2 {
                            self.pending.extend_from_slice(&pkt[2..]);
                        }
                    }
                }
                Err(rusb::Error::Timeout) => {}
                Err(e) => return Err(Error::Jtag(format!("USB read: {e}"))),
            }
            if Instant::now() > deadline {
                return Err(Error::Jtag(format!("MPSSE read timeout ({}/{n} bytes)", self.pending.len())));
            }
        }
        Ok(self.pending.drain(..n).collect())
    }

    fn xfer(&mut self, cmd: &[u8], nread: usize) -> Result<Vec<u8>> {
        if nread > 0 {
            let mut c = cmd.to_vec();
            c.push(SEND_IMMEDIATE);
            self.write(&c)?;
            self.read(nread)
        } else {
            self.write(cmd)?;
            Ok(vec![])
        }
    }

    fn tms(bits: u8, count: u8, tdi: u8, read: bool) -> [u8; 3] {
        [if read { 0x6B } else { 0x4B }, count - 1, (bits & 0x7F) | (tdi << 7)]
    }
}

impl Jtag for MpsseJtag {
    fn reset(&mut self) -> Result<()> {
        // 5x TMS=1 -> Test-Logic-Reset, then TMS=0 -> Run-Test-Idle
        let mut c = Self::tms(0x1F, 5, 0, false).to_vec();
        c.extend(Self::tms(0x00, 1, 0, false));
        self.xfer(&c, 0)?;
        Ok(())
    }

    fn scan(&mut self, ir: bool, nbits: usize, tdi: &BigUint, read: bool, idle: u8) -> Result<Option<BigUint>> {
        if nbits < 1 {
            return Err(Error::Jtag("empty scan".into()));
        }
        // Same TAP path as Lattice's FTCJTAG: Run-Test-Idle -> Capture -> Exit1 -> Pause
        // -> Exit2 -> Shift. IR: 1,1,0,1,0,1,0   DR: 1,0,1,0,1,0   (TMS, LSB first)
        let mut cmd: Vec<u8> = if ir { Self::tms(0b0101011, 7, 0, false) } else { Self::tms(0b010101, 6, 0, false) }.to_vec();
        let n = nbits - 1; // the last bit goes out with TMS=1
        let (nbytes, nrem) = (n / 8, n % 8);
        let mut data = tdi.to_bytes_le();
        data.resize(nbits.div_ceil(8) + 1, 0);
        let mut resp: Vec<u8> = vec![];
        let mut pend = 0usize; // bytes of response queued in cmd
        let mut off = 0;
        while off < nbytes {
            let chunk = (nbytes - off).min(if read { READ_CHUNK } else { 65536 });
            cmd.extend([if read { 0x39 } else { 0x19 }, ((chunk - 1) & 0xFF) as u8, ((chunk - 1) >> 8) as u8]);
            cmd.extend_from_slice(&data[off..off + chunk]);
            off += chunk;
            if read {
                pend += chunk;
                if pend >= READ_CHUNK {
                    resp.extend(self.xfer(&cmd, pend)?);
                    cmd.clear();
                    pend = 0;
                }
            }
        }
        if nrem > 0 {
            cmd.extend([if read { 0x3B } else { 0x1B }, (nrem - 1) as u8, data[nbytes]]);
            if read {
                pend += 1;
            }
        }
        let last = ((tdi >> (nbits - 1)) & BigUint::from(1u8)).to_u8().unwrap_or(0);
        cmd.extend(Self::tms(0b1, 1, last, read)); // -> Exit1
        if read {
            pend += 1;
        }
        // Exit1 -> Pause -> Exit2 -> Update -> Run-Test-Idle (x idle): the core needs TCK edges
        // in Run-Test-Idle after Update for a write to take effect (Lattice gives 2)
        cmd.extend(if idle == 2 { Self::tms(0b00110, 5, 0, false) } else { Self::tms(0b0110, 4, 0, false) });
        resp.extend(self.xfer(&cmd, if read { pend } else { 0 })?);
        if !read {
            return Ok(None);
        }
        let mut bytes = resp[..nbytes].to_vec();
        let mut p = nbytes;
        if nrem > 0 {
            bytes.push(resp[p] >> (8 - nrem));
            p += 1;
        }
        let mut v = BigUint::from_bytes_le(&bytes);
        if (resp[p] >> 7) & 1 == 1 {
            v.set_bit((nbits - 1) as u64, true);
        }
        Ok(Some(v))
    }

    fn clocks(&mut self, mut n: usize) -> Result<()> {
        let mut c = vec![];
        while n > 0 {
            let k = n.min(8);
            c.extend([0x8E, (k - 1) as u8]);
            n -= k;
        }
        self.xfer(&c, 0)?;
        Ok(())
    }

    fn delay(&mut self, s: f64) {
        std::thread::sleep(Duration::from_secs_f64(s.max(0.0)));
    }

    fn close(&mut self) {
        let _ = self.ctrl(SIO_SET_BITMODE, BITMODE_RESET << 8);
        let _ = self.h.release_interface(self.iface);
    }
}

impl Drop for MpsseJtag {
    fn drop(&mut self) {
        let _ = self.h.release_interface(self.iface);
    }
}

// ----------------------------------------------------------------------------
// Replay of a recorded session (offline verification)
// ----------------------------------------------------------------------------

#[derive(Debug, Clone)]
enum Event {
    Scan { ir: bool, bits: usize, read: bool, tdi: Option<BigUint>, tdo: Option<BigUint> },
    Clocks(usize),
}

/// Checks every scan/clock against a recorded Lattice session (trace.log) and answers
/// reads with the recorded TDO. TAP moves are not compared (our paths differ from
/// Lattice's but pass through the same Capture/Shift/Update).
pub struct ReplayJtag {
    events: Vec<Event>,
    pos: usize,
    pub checked: usize,
}

fn hex_le(h: Option<&str>, bits: usize) -> Option<BigUint> {
    let h = h?;
    if h.is_empty() || h == "-" {
        return None;
    }
    let bytes: Vec<u8> = (0..h.len() / 2).filter_map(|i| u8::from_str_radix(&h[2 * i..2 * i + 2], 16).ok()).collect();
    let v = BigUint::from_bytes_le(&bytes);
    Some(v & crate::analyzer::config::ones(bits))
}

impl ReplayJtag {
    pub fn open(trace_path: &str) -> Result<Self> {
        let text = std::fs::read(trace_path).map_err(|e| Error::Io(format!("{trace_path}: {e}")))?;
        let text = String::from_utf8_lossy(&text);
        let mut events = vec![];
        for line in text.lines() {
            let p: Vec<&str> = line.split_whitespace().collect();
            if p.len() < 4 {
                continue;
            }
            let ev = p[3];
            let kv: std::collections::HashMap<&str, &str> = p[4..].iter().filter_map(|x| x.split_once('=')).collect();
            if ev.starts_with("SCAN_") {
                let bits: usize = kv.get("bits").and_then(|b| b.parse().ok()).unwrap_or(0);
                events.push(Event::Scan {
                    ir: kv.get("reg") == Some(&"IR"),
                    bits,
                    read: kv.contains_key("tdo") && ev != "SCAN_W",
                    tdi: hex_le(kv.get("tdi").copied(), bits),
                    tdo: hex_le(kv.get("tdo").copied(), bits),
                });
            } else if ev == "CLOCKS" {
                events.push(Event::Clocks(kv.get("n").and_then(|b| b.parse().ok()).unwrap_or(0)));
            }
        }
        Ok(ReplayJtag { events, pos: 0, checked: 0 })
    }

    fn next(&mut self, what: &str) -> Result<Event> {
        let e = self.events.get(self.pos).cloned().ok_or_else(|| {
            Error::ReplayMismatch(format!("#{}: tool did {what}, recording has ended", self.pos))
        })?;
        self.pos += 1;
        Ok(e)
    }

    pub fn remaining(&self) -> usize {
        self.events.len() - self.pos
    }
}

impl Jtag for ReplayJtag {
    fn reset(&mut self) -> Result<()> {
        Ok(())
    }

    fn scan(&mut self, ir: bool, nbits: usize, tdi: &BigUint, read: bool, _idle: u8) -> Result<Option<BigUint>> {
        let what = format!("{} {nbits}b tdi={tdi:x} read={}", if ir { "IR" } else { "DR" }, py_bool(read));
        let e = self.next(&what)?;
        match &e {
            Event::Scan { ir: eir, bits, read: eread, tdi: etdi, tdo } => {
                let etdi = etdi.clone().unwrap_or_default();
                if *eir != ir || *bits != nbits || &etdi != tdi || *eread != read {
                    let exp = format!("{} {bits}b tdi={etdi:x} read={}", if *eir { "IR" } else { "DR" }, py_bool(*eread));
                    let pad = format!("{}", self.pos).len() + 3;
                    return Err(Error::ReplayMismatch(format!("#{}: tool: {what}\n{:>pad$}rec:  {exp}", self.pos - 1, "")));
                }
                self.checked += 1;
                Ok(if read { Some(tdo.clone().unwrap_or_default()) } else { None })
            }
            Event::Clocks(n) => Err(Error::ReplayMismatch(format!("#{}: tool: {what}\n   rec:  CLOCKS {n}", self.pos - 1))),
        }
    }

    fn clocks(&mut self, n: usize) -> Result<()> {
        let e = self.next(&format!("CLOCKS {n}"))?;
        match e {
            Event::Clocks(m) if m == n => {
                self.checked += 1;
                Ok(())
            }
            other => Err(Error::ReplayMismatch(format!("#{}: tool: CLOCKS {n}, rec: {other:?}", self.pos - 1))),
        }
    }

    fn delay(&mut self, _s: f64) {}

    fn next_is_write(&self, word: &BigUint, skip_reads: usize) -> Option<bool> {
        let mut reads = 0.0;
        for e in &self.events[self.pos..] {
            match e {
                Event::Clocks(_) => continue,
                Event::Scan { ir, bits, tdi, .. } => {
                    if *ir || *bits == 21 {
                        continue;
                    }
                    let t = tdi.clone().unwrap_or_default();
                    if *bits == 36 && t.bit(34) {
                        reads += 0.5; // read request or readback
                        if reads <= skip_reads as f64 {
                            continue;
                        }
                        return Some(false);
                    }
                    return Some(*bits == 36 && &t == word);
                }
            }
        }
        Some(false)
    }

    fn replay_stats(&self) -> Option<(usize, usize)> {
        Some((self.checked, self.remaining()))
    }
}

fn py_bool(b: bool) -> &'static str {
    if b { "True" } else { "False" }
}


#[cfg(test)]
mod tests {
    use super::parse_url;

    #[test]
    fn urls() {
        assert_eq!(parse_url("ftdi://0x0403:0x6010/1").unwrap(), (0x0403, 0x6010, None, 1));
        assert_eq!(parse_url("ftdi://0x0403:0x6010:FT123/2").unwrap(), (0x0403, 0x6010, Some("FT123".into()), 2));
        assert!(parse_url("ftdi://0x0403:0x6010:/1").is_err());
        assert!(parse_url("usb://x").is_err());
    }
}
