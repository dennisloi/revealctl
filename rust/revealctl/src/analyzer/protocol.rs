//! Reveal logic-analyzer protocol over ECP5 JTAG (docs/protocol.md).
//!
//! ER2 word (36 bits): [35] odd parity, [34] 1=read, [31:28] space, [27:16] addr, [15:0] data.
//! Every sequence mirrors what Diamond 3.14's Reveal Analyzer sends,
//! including the ER1 hub select (0x16) and the IR 0x00 "reselects",
//! so that a recorded Diamond session can be replayed scan-for-scan.

use std::time::Instant;

use num_bigint::BigUint;
use num_traits::{ToPrimitive, Zero};

use super::config::{is_edge, is_mask_op, ones, Core, Settings, TriggerExpr, OP_SERIAL};
use super::expr::Step;
use super::jtag::Jtag;
use crate::error::{Error, Result};

pub const IR_ER1: u64 = 0x32;
pub const IR_ER2: u64 = 0x38;
pub const IR_NULL: u64 = 0x00;
pub const ER1_BITS: usize = 21;
pub const ER1_HUB_SELECT: u64 = 0x16; // observed with 1 core
pub const READ_CLOCKS: usize = 6; // TCKs in Run-Test-Idle between read request and readback
pub const TRIG_PIPELINE: usize = 5; // 3:001 = samples before the trigger + 5
pub const MIN_POST: usize = 1; // 3:002 = 0 makes the core capture one extra buffer
pub const MAGIC: u16 = 0xA5A5; // RD 3:009

// 3:000 control (write) / status (read)
pub const CTL_ARM: u16 = 0x1;
pub const CTL_STOP: u16 = 0x2;
pub const CTL_ACK: u16 = 0x4;
pub const CTL_MANUAL: u16 = 0xB;
pub const ST_RUNNING: u16 = 3;
pub const ST_DONE: u16 = 5;

/// Pause after every register write: back-to-back writes occasionally do not reach the
/// core's sample-clock domain intact. Override with REVEALCTL_WRITE_GAP=<seconds>.
pub fn write_gap() -> f64 {
    std::env::var("REVEALCTL_WRITE_GAP").ok().and_then(|v| v.parse().ok()).unwrap_or(0.001)
}

pub fn er2_word(read: bool, space: u8, addr: u16, data: u16) -> u64 {
    let mut v = ((read as u64) << 34) | (((space & 0xF) as u64) << 28) | (((addr & 0xFFF) as u64) << 16) | data as u64;
    if v.count_ones() % 2 == 0 {
        v |= 1 << 35;
    }
    v
}

pub fn state_bits(max_seq: usize) -> usize {
    (usize::BITS - (max_seq.max(1) - 1).leading_zeros()) as usize
}

/// Concatenated trigger-expression memories, TE1 in the low bits.
/// TE entry (tus << sbits) | s  =  sequence step s evaluated for TU-match vector tus.
pub fn te_tables(core: &Core, steps_per_te: &[Vec<Step>], n_tus: usize) -> (BigUint, usize) {
    let mut total = 0usize;
    for te in &core.tes {
        total += 1 << (n_tus + state_bits(te.max_seq));
    }
    let mut words = vec![0u64; total.div_ceil(64).max(1)];
    let mut shift = 0usize;
    for (te, steps) in core.tes.iter().zip(steps_per_te) {
        let sb = state_bits(te.max_seq);
        let size = 1 << (n_tus + sb);
        for tus in 0..(1u64 << n_tus) {
            for (s, st) in steps.iter().enumerate() {
                if st.eval(tus) {
                    let b = shift + ((tus as usize) << sb) + s;
                    words[b / 64] |= 1 << (b % 64);
                }
            }
        }
        shift += size;
    }
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    (BigUint::from_bytes_le(&bytes), shift)
}

/// (last state, NEXT flags, consecutive flags, [count-1 per level]) for one TE.
pub fn te_registers(te: &TriggerExpr, steps: &[Step]) -> (u16, u16, u16, Vec<u16>) {
    let mut counts = vec![0u16; te.max_seq];
    if steps.is_empty() {
        return (0, 0, 0, counts);
    }
    let (mut nxt, mut cons) = (0u16, 0u16);
    for (lvl, st) in steps.iter().enumerate() {
        if lvl < counts.len() {
            counts[lvl] = (st.count - 1) as u16;
        }
        if st.consecutive {
            cons |= 1 << lvl;
        }
        if st.link.as_deref() == Some("NEXT") {
            nxt |= 1 << (lvl - 1);
        }
    }
    ((steps.len() - 1) as u16, nxt, cons, counts)
}

/// How a wait ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaitResult {
    /// every segment of the buffer filled
    Done,
    /// a multiple-trigger capture has the requested number of triggers
    Count,
    /// user stop after at least one trigger
    Stopped,
    /// user stop, nothing captured
    Aborted,
    Timeout,
}

pub type LogFn = Box<dyn FnMut(&str) + Send>;

/// Readout of the trace buffer: (raw samples, pre 3:001, [(filled 3:100, pointer 3:20k)])
pub type Readout = (Vec<BigUint>, usize, Vec<(u16, u16)>);

pub struct RevealCore<'a> {
    pub j: &'a mut dyn Jtag,
    log: Option<LogFn>,
    gap: f64,
}

impl<'a> RevealCore<'a> {
    pub fn new(j: &'a mut dyn Jtag, log: Option<LogFn>) -> Self {
        RevealCore { j, log, gap: write_gap() }
    }

    fn logm(&mut self, m: impl FnOnce() -> String) {
        if let Some(l) = self.log.as_mut() {
            l(&m());
        }
    }

    // -- JTAG level -----------------------------------------------------------
    fn ir(&mut self, v: u64) -> Result<()> {
        self.j.scan(true, 8, &BigUint::from(v), false, 2)?;
        Ok(())
    }

    pub fn er1(&mut self) -> Result<()> {
        self.ir(IR_ER1)?;
        self.j.scan(false, ER1_BITS, &BigUint::from(ER1_HUB_SELECT), false, 2)?;
        self.ir(IR_ER2)
    }

    pub fn reselect(&mut self) -> Result<()> {
        self.ir(IR_NULL)?;
        self.ir(IR_ER2)
    }

    // -- ER2 register access --------------------------------------------------
    pub fn wr(&mut self, space: u8, addr: u16, data: u16, idle: u8) -> Result<()> {
        self.logm(|| format!("WR {space:x}:{addr:03x} {data:04x}"));
        self.j.scan(false, 36, &BigUint::from(er2_word(false, space, addr, data)), false, idle)?;
        if self.gap > 0.0 {
            self.j.delay(self.gap);
        }
        Ok(())
    }

    pub fn rd(&mut self, space: u8, addr: u16) -> Result<u16> {
        let w = er2_word(true, space, addr, 0);
        let wb = BigUint::from(w);
        self.j.scan(false, 36, &wb, false, 2)?;
        self.j.clocks(READ_CLOCKS)?;
        self.j.delay(0.001);
        let r = self.j.scan(false, 36, &wb, true, 2)?.unwrap_or_default().to_u64().unwrap_or(0);
        if r.count_ones() % 2 == 0 {
            return Err(Error::Protocol(format!("parity error reading {space:x}:{addr:03x}: {r:09x}")));
        }
        if (r >> 16) & 0x3FFFF != (w >> 16) & 0x3FFFF {
            return Err(Error::Protocol(format!("bad echo reading {space:x}:{addr:03x}: {r:09x} (sent {w:09x})")));
        }
        let d = (r & 0xFFFF) as u16;
        self.logm(|| format!("RD {space:x}:{addr:03x} -> {d:04x}"));
        Ok(d)
    }

    // -- session phases (order as observed from Diamond) ----------------------
    /// Reset TAP, select the core, read magic + signature. Returns (signature, por_status):
    /// por_status is the 3:000 status of a POR core that armed itself at power-up.
    pub fn connect(&mut self, por: bool) -> Result<(u32, Option<u16>)> {
        self.j.reset()?;
        self.er1()?;
        self.reselect()?;
        self.reselect()?;
        self.rd(2, 0x000)?;
        self.reselect()?;
        self.wr(2, 0x000, 0, 2)?;
        let st = self.rd(3, 0x000)?;
        if por && (st == ST_RUNNING || st == ST_DONE) {
            let lo = self.rd(3, 0x007)? as u32;
            let hi = self.rd(3, 0x008)? as u32;
            return Ok(((hi << 16) | lo, Some(st)));
        }
        if por {
            self.rd(3, 0x000)?;
        }
        self.wr(3, 0x000, 0, 2)?;
        let magic = self.rd(3, 0x009)?;
        let lo = self.rd(3, 0x007)? as u32;
        let hi = self.rd(3, 0x008)? as u32;
        if magic != MAGIC {
            return Err(Error::Protocol(format!("no Reveal core answered (3:009 = {magic:04x}, expected {MAGIC:04x})")));
        }
        Ok(((hi << 16) | lo, None))
    }

    /// steps_per_te: parsed sequence per TE (empty = TE disabled).
    pub fn configure(&mut self, core: &Core, steps_per_te: &[Vec<Step>], settings: &Settings, pre: usize, post: usize) -> Result<()> {
        for t in &core.tus {
            let base = ((t.id - 1) * 0x100) as u16;
            let words = t.width.div_ceil(16);
            if t.op != OP_SERIAL {
                self.wr(0, base, t.op as u16, 2)?;
            }
            // edge operators: the value selects the watched bits; the core takes "ignore" bits
            let emask = if is_edge(t.op) { ones(t.width) ^ (&t.value & ones(t.width)) } else { t.mask.clone() };
            for k in 0..words {
                let w = |v: &BigUint| ((v >> (16 * k)) & BigUint::from(0xFFFFu32)).to_u16().unwrap_or(0);
                if !is_edge(t.op) {
                    self.wr(0, base + 0x10 + k as u16, w(&t.value), 2)?;
                }
                if is_mask_op(t.op) || is_edge(t.op) {
                    self.wr(0, base + 0x20 + k as u16, w(&emask), 2)?;
                }
            }
        }
        for (i, (te, steps)) in core.tes.iter().zip(steps_per_te).enumerate() {
            let base = (i * 0x100) as u16;
            let (last, nxt, cons, counts) = te_registers(te, steps);
            self.wr(1, base, last, 2)?;
            self.wr(1, base + 0x004, nxt, 2)?;
            self.wr(1, base + 0x003, cons, 2)?;
            for (lvl, c) in counts.iter().enumerate() {
                self.wr(1, base + 0x010 + lvl as u16, *c, 2)?;
            }
        }
        self.rd(1, 0x005)?;
        self.wr(1, 0x002, 0, 2)?;
        self.wr(1, 0x001, 0, 1)?; // Lattice goes straight on into the table scan
        let (table, nbits) = te_tables(core, steps_per_te, core.tus.len());
        self.logm(|| format!("TE tables {nbits}b = {table:x}"));
        self.j.scan(false, nbits, &table, false, 2)?;
        self.rd(1, 0x005)?;
        if core.event_cnt > 0 && settings.final_count > 0 {
            self.wr(2, 0x001, (settings.final_count - 1) as u16, 2)?;
        }
        let en: u16 = steps_per_te.iter().enumerate().filter(|(_, s)| !s.is_empty()).map(|(i, _)| 1u16 << i).sum();
        self.wr(2, 0x002, en, 2)?;
        let v = self.rd(2, 0x000)?;
        self.wr(2, 0x000, (v & !1) | settings.and_all as u16, 2)?;
        if core.capture_mode != 0 {
            let s = if settings.samples > 0 { settings.samples } else { core.depth };
            self.wr(3, 0x005, (core.depth / s - 1) as u16, 2)?;
        }
        self.wr(3, 0x001, pre as u16, 2)?;
        self.wr(3, 0x002, post as u16, 2)?;
        Ok(())
    }

    pub fn arm(&mut self) -> Result<()> {
        self.er1()?;
        self.reselect()?;
        self.wr(3, 0x000, CTL_ARM, 2)
    }

    pub fn manual_trigger(&mut self) -> Result<()> {
        self.wr(3, 0x000, CTL_MANUAL, 2)
    }

    pub fn stop(&mut self) -> Result<()> {
        self.wr(3, 0x000, CTL_STOP, 2)
    }

    /// One status poll -> (status 3:000, triggers seen 3:003, triggers done 3:004).
    /// manual: issue a manual trigger inside the poll, where Diamond does.
    pub fn poll(&mut self, manual: bool) -> Result<(u16, u16, u16)> {
        self.er1()?;
        let mut s0 = self.rd(3, 0x000)?;
        if manual {
            s0 = self.rd(3, 0x000)?;
            self.manual_trigger()?;
        }
        self.reselect()?;
        let s3 = self.rd(3, 0x003)?;
        self.reselect()?;
        let s4 = self.rd(3, 0x004)?;
        Ok((s0, s3, s4))
    }

    /// Poll until the capture is complete.
    #[allow(clippy::too_many_arguments)]
    pub fn wait(
        &mut self,
        triggers: usize,
        segments: usize,
        timeout: Option<f64>,
        interval: f64,
        mut manual_at: Option<f64>,
        on_poll: &mut dyn FnMut(u16, u16, u16),
        stop_flag: &dyn Fn() -> bool,
        manual_flag: &mut dyn FnMut() -> bool,
    ) -> Result<WaitResult> {
        let t0 = Instant::now();
        let period = manual_at.unwrap_or(0.0).max(0.5);
        let manual_word = BigUint::from(er2_word(false, 3, 0, CTL_MANUAL));
        loop {
            let el = t0.elapsed().as_secs_f64();
            let mut fire = false;
            if let Some(at) = manual_at {
                fire = match self.j.next_is_write(&manual_word, 2) {
                    Some(f) => f, // replay: follow the recording
                    None => el >= at,
                };
                if fire {
                    manual_at = Some(el + period); // Diamond allows one manual trigger per segment
                }
            }
            if manual_flag() {
                fire = true;
            }
            let (s0, s3, s4) = self.poll(fire)?;
            on_poll(s0, s3, s4);
            if s0 == ST_DONE || s4 as usize >= segments {
                return Ok(WaitResult::Done);
            }
            if s4 as usize >= triggers {
                return Ok(WaitResult::Count);
            }
            if stop_flag() {
                if s4 > 0 {
                    return Ok(WaitResult::Stopped);
                }
                self.stop()?;
                return Ok(WaitResult::Aborted);
            }
            if let Some(t) = timeout {
                if el > t {
                    return Ok(WaitResult::Timeout);
                }
            }
            self.j.delay(interval);
        }
    }

    /// done: the core finished (acknowledge); else stop the still-running core.
    pub fn readout(&mut self, core: &Core, width: usize, samples: usize, triggers: usize, done: bool) -> Result<Readout> {
        if done {
            self.rd(3, 0x000)?;
            self.rd(3, 0x000)?;
            self.wr(3, 0x000, CTL_ACK, 2)?;
            self.reselect()?;
            self.rd(3, 0x000)?;
            self.reselect()?;
            self.wr(3, 0x000, CTL_ACK, 2)?;
            self.reselect()?;
        } else {
            self.rd(3, 0x000)?;
            self.reselect()?;
            let st = self.rd(3, 0x000)?;
            self.reselect()?;
            self.wr(3, 0x000, if st == ST_DONE { CTL_ACK } else { CTL_STOP }, 2)?;
            self.reselect()?;
        }
        self.rd(3, 0x003)?;
        let ndone = self.rd(3, 0x004)? as usize;
        self.rd(3, 0x006)?;
        self.rd(3, 0x005)?;
        self.rd(3, 0x00A)?;
        self.reselect()?;
        let nseg = if core.capture_mode != 0 { triggers.min(ndone) } else { 1 }.max(1);
        let n = samples * nseg;
        self.wr(8, 0x000, 0, 2)?;
        let bulk = self.j.scan(false, n * width, &BigUint::zero(), true, 2)?.unwrap_or_default();
        self.rd(3, 0x00A)?;
        self.rd(3, 0x00A)?;
        let pre = self.rd(3, 0x001)? as usize;
        self.rd(3, 0x002)?;
        let mut segs = vec![];
        for k in 0..nseg {
            let full = self.rd(3, 0x100)?;
            let ptr = self.rd(3, 0x200 + k as u16)?;
            segs.push((full, ptr));
        }
        Ok((split_samples(&bulk, n, width), pre, segs))
    }
}

/// bulk scan -> one integer per sample (sample s, bit b at bulk bit s*width + b)
pub fn split_samples(bulk: &BigUint, n: usize, width: usize) -> Vec<BigUint> {
    let digits = bulk.to_u64_digits();
    (0..n).map(|s| extract(&digits, s * width, width)).collect()
}

/// bits [off, off+w) of a little-endian u64 vector
pub fn extract(d: &[u64], off: usize, w: usize) -> BigUint {
    let mut out = vec![0u64; w.div_ceil(64).max(1)];
    for (k, o) in out.iter_mut().enumerate() {
        let b = off + 64 * k;
        let (i, sh) = (b / 64, b % 64);
        let lo = d.get(i).copied().unwrap_or(0) >> sh;
        let hi = if sh > 0 { d.get(i + 1).copied().unwrap_or(0) << (64 - sh) } else { 0 };
        *o = lo | hi;
    }
    let rem = w % 64;
    if rem > 0 {
        let last = out.len() - 1;
        out[last] &= (1u64 << rem) - 1;
    }
    let bytes: Vec<u8> = out.iter().flat_map(|x| x.to_le_bytes()).collect();
    BigUint::from_bytes_le(&bytes)
}

/// Ring-buffer segments -> [(chronological samples, trigger index)], one per trigger.
/// Segment k's sample at index `pre` sits at buffer address 3:20k. If the segment was not
/// filled before the trigger (3:100 bit k = 0) only addresses base..3:20k+post are valid.
pub fn unroll(raw: &[BigUint], samples: usize, pre: usize, post: usize, segs: &[(u16, u16)]) -> Vec<(Vec<BigUint>, i64)> {
    let mut out = vec![];
    for (k, &(full, ptr)) in segs.iter().enumerate() {
        let seg = &raw[k * samples..((k + 1) * samples).min(raw.len())];
        if (full >> k) & 1 == 1 {
            let start = (ptr as i64 - pre as i64).rem_euclid(samples as i64) as usize;
            let mut v = seg[start..].to_vec();
            v.extend_from_slice(&seg[..start]);
            out.push((v, pre as i64 - TRIG_PIPELINE as i64));
        } else {
            let p = ptr as usize % samples;
            out.push((seg[..samples.min(p + post + 1)].to_vec(), p as i64 - TRIG_PIPELINE as i64));
        }
    }
    out
}
