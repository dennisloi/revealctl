//! High-level capture flow shared by the CLI and the Python bindings: trigger setup from
//! .rvs + options (everything the Analyzer's LA Trigger tab offers), run, decode.

use num_bigint::BigUint;
use num_traits::Zero;

use super::config::{self, apply_tu, is_edge, ones, op_name, operator, Core, Position, Settings};
use super::expr::{self, Step};
use super::protocol::{unroll, RevealCore, WaitResult, MIN_POST, TRIG_PIPELINE};
use crate::error::{value_err, Result};

/// Trigger options, as on the command line (`--tu TU1=0x12xx`, `--op TU2=">="`, ...).
#[derive(Debug, Clone, Default)]
pub struct TriggerOptions {
    /// take TU/TE settings and trigger options from this .rvs first
    pub rvs: Option<String>,
    /// "TUn=OP"
    pub op: Vec<String>,
    /// "TUn=VALUE"
    pub tu: Vec<String>,
    /// "[TEn=]EXPR"
    pub te: Vec<String>,
    pub te_off: Vec<String>,
    pub and_all: bool,
    pub or_all: bool,
    pub final_count: Option<usize>,
    pub samples: Option<usize>,
    pub triggers: Option<usize>,
    /// pre | center | post | N
    pub pos: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Row {
    /// sample time in clocks
    pub t: u64,
    /// segment (trigger) number
    pub seg: usize,
    pub trig: bool,
    /// one value per signal
    pub v: Vec<BigUint>,
}

#[derive(Debug, Clone)]
pub struct Capture {
    pub signals: Vec<(String, usize)>,
    pub rows: Vec<Row>,
    pub note: String,
}

#[derive(Debug, Clone)]
pub enum Outcome {
    Captured(Capture),
    NoTrigger { timeout: bool },
}

pub fn parse_position(p: &str) -> Result<Position> {
    let p = p.trim().to_lowercase();
    Ok(match p.as_str() {
        "pre" => Position::Pre,
        "center" => Position::Center,
        "post" => Position::Post,
        _ if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => Position::At(p.parse().unwrap()),
        _ => return value_err(format!("--pos must be pre, center, post or a number, not '{p}'")),
    })
}

/// -> (settings, parsed steps per TE, samples before the trigger)
pub fn setup_trigger(o: &TriggerOptions, core: &mut Core) -> Result<(Settings, Vec<Vec<Step>>, usize)> {
    let mut s = match &o.rvs {
        Some(p) => config::load_rvs(p, core)?,
        None => Settings::default(),
    };
    let find_tu = |core: &Core, name: &str| -> Option<usize> {
        let up = name.trim().to_uppercase();
        core.tus.iter().position(|t| t.name.to_uppercase() == up || format!("TU{}", t.id) == up)
    };
    for spec in &o.op {
        let (name, op) = spec.split_once('=').ok_or_else(|| crate::Error::Value(format!("--op {spec}: expected TUn=OP")))?;
        let i = find_tu(core, name).ok_or_else(|| crate::Error::Value(format!("no trigger unit {name}")))?;
        let Some(code) = operator(op) else {
            return value_err(format!(
                "unknown operator '{op}' (known: !=, <, <=, ==, >, >=, falling edge, rising edge, serial compare)"
            ));
        };
        apply_tu(&mut core.tus[i], Some(code), None, None)?;
    }
    for spec in &o.tu {
        let (name, val) = spec.split_once('=').ok_or_else(|| crate::Error::Value(format!("--tu {spec}: expected TUn=VALUE")))?;
        let i = find_tu(core, name).ok_or_else(|| crate::Error::Value(format!("no trigger unit {name}")))?;
        apply_tu(&mut core.tus[i], None, Some(val), None)?;
    }
    for t in core.tus.iter_mut() {
        // edge operator without bits selected: watch every bit (GUI default)
        if is_edge(t.op) && t.value.is_zero() {
            t.value = ones(t.width);
        }
    }
    let find_te = |core: &Core, name: &str| -> Option<usize> {
        let up = name.trim().to_uppercase();
        core.tes.iter().position(|t| t.name.to_uppercase() == up || format!("TE{}", t.id) == up)
    };
    for spec in &o.te {
        let (head, rest) = spec.split_once('=').unwrap_or((spec, ""));
        let (i, e) = match find_te(core, head) {
            Some(i) if !rest.is_empty() => (i, rest),
            _ => (0, spec.as_str()),
        };
        if let Some(t) = core.tes.get_mut(i) {
            t.expr = e.trim().to_string();
            t.enable = true;
        }
    }
    for name in &o.te_off {
        let i = find_te(core, name).ok_or_else(|| crate::Error::Value(format!("no trigger expression {name}")))?;
        core.tes[i].enable = false;
    }
    if !core.tes.iter().any(|t| t.enable && !t.expr.is_empty()) {
        if let Some(t) = core.tes.first_mut() {
            t.expr = "TU1".into();
            t.enable = true;
        }
    }
    if o.and_all {
        s.and_all = true;
    }
    if o.or_all {
        s.and_all = false;
    }
    if let Some(f) = o.final_count {
        s.final_count = f;
    }
    if let Some(n) = o.samples.filter(|n| *n > 0) {
        s.samples = n;
    }
    if let Some(n) = o.triggers.filter(|n| *n > 0) {
        s.triggers = n;
    }
    if let Some(p) = &o.pos {
        s.position = parse_position(p)?;
    }

    let names: Vec<String> = core.tus.iter().map(|t| t.name.clone()).collect();
    let mut steps = vec![];
    for t in &core.tes {
        if !(t.enable && !t.expr.is_empty()) {
            steps.push(vec![]);
            continue;
        }
        let st = expr::parse(&t.expr, &names)?;
        if st.len() > t.max_seq {
            return value_err(format!("{}: sequence depth {} > max sequence depth {} (Inserter)", t.name, st.len(), t.max_seq));
        }
        for x in &st {
            if x.count > t.max_cnt.max(1) {
                return value_err(format!("{}: count {} > max event counter {} (Inserter)", t.name, x.count, t.max_cnt));
            }
        }
        steps.push(st);
    }
    if s.final_count > 0 && core.event_cnt == 0 {
        return value_err("core was built without the final event counter");
    }
    if s.final_count > core.event_cnt {
        return value_err(format!("final event count {} > maximum {}", s.final_count, core.event_cnt));
    }
    let big_s = if s.samples > 0 { s.samples } else { core.depth };
    if core.capture_mode == 0 {
        if big_s != core.depth || s.triggers != 1 {
            return value_err("core is built for single trigger capture (no --samples/--triggers)");
        }
    } else {
        if !big_s.is_power_of_two() || !(core.min_samples <= big_s && big_s <= core.depth) {
            return value_err(format!("--samples must be a power of 2 in {}..{}", core.min_samples, core.depth));
        }
        if s.triggers < 1 || big_s * s.triggers > core.depth {
            return value_err(format!("--triggers x --samples must not exceed the buffer depth {}", core.depth));
        }
    }
    s.samples = big_s;
    let max_pos = big_s as i64 - 1 - TRIG_PIPELINE as i64 - MIN_POST as i64;
    let pos: i64 = match s.position {
        Position::Pre => (big_s / 16) as i64,
        Position::Center => (big_s / 2) as i64,
        Position::Post => ((big_s - big_s / 16) as i64).min(max_pos),
        Position::At(n) => n as i64,
    };
    if pos < 0 || pos > max_pos {
        return value_err(format!("--pos must be pre, center, post or 0..{max_pos}"));
    }
    Ok((s, steps, pos as usize))
}

/// "TE1: TU1 THEN TU2  -> (TU1) THEN (TU2)" lines and the TU setup, as the CLI prints them.
pub fn describe(core: &Core, steps: &[Vec<Step>]) -> Vec<String> {
    let mut out = vec![];
    for (t, st) in core.tes.iter().zip(steps) {
        if !st.is_empty() {
            let rep: Vec<String> = st.iter().map(|x| x.to_string()).collect();
            out.push(format!("{}: {}  -> {}", t.name, t.expr, rep.join(" ")));
        }
    }
    for t in &core.tus {
        out.push(format!("  {} {}: {} value=0x{:x} mask=0x{:x}", t.name, t.signals, op_name(t.op), t.value, t.mask));
    }
    out
}

/// Samples -> (signal list [(name, width)], rows) for display and export.
pub fn decode(core: &Core, segs: &[(Vec<BigUint>, i64)], use_ts: bool) -> (Vec<(String, usize)>, Vec<Row>) {
    enum F<'a> {
        Trace(&'a [usize]),
        Slice(usize, usize),
    }
    let mut sigs: Vec<(String, usize)> = core.trace.iter().map(|s| (s.name.clone(), s.bits.len())).collect();
    let mut fields: Vec<F> = core.trace.iter().map(|s| F::Trace(&s.bits)).collect();
    let mut off = core.width;
    if core.inc_trig {
        for (name, w) in &core.trig_signals {
            sigs.push((format!("trig_{name}"), *w));
            fields.push(F::Slice(off, *w));
            off += w;
        }
    }
    if core.timestamp > 0 {
        sigs.push(("reveal_timestamp".into(), core.timestamp));
        fields.push(F::Slice(off, core.timestamp));
    }
    let mut rows: Vec<Row> = vec![];
    let mut prev_ts: Option<BigUint> = None;
    for (k, (seg, pos)) in segs.iter().enumerate() {
        for (i, smp) in seg.iter().enumerate() {
            let vals: Vec<BigUint> = fields
                .iter()
                .map(|f| match f {
                    F::Trace(bits) => {
                        let mut v = BigUint::zero();
                        for (n, b) in bits.iter().enumerate() {
                            if smp.bit(*b as u64) {
                                v.set_bit(n as u64, true);
                            }
                        }
                        v
                    }
                    F::Slice(o, w) => (smp >> *o) & ones(*w),
                })
                .collect();
            let t = match rows.last() {
                None => 0,
                Some(last) if use_ts && core.timestamp > 0 => {
                    let m = BigUint::from(1u8) << core.timestamp;
                    let cur = vals.last().unwrap();
                    let p = prev_ts.clone().unwrap_or_default();
                    let d = ((cur + &m) - (p % &m)) % &m;
                    let d: u64 = num_traits::ToPrimitive::to_u64(&d).unwrap_or(1);
                    last.t + if d == 0 { 1 } else { d }
                }
                Some(last) => last.t + 1,
            };
            prev_ts = if core.timestamp > 0 { vals.last().cloned() } else { None };
            rows.push(Row { t, seg: k, trig: i as i64 == *pos, v: vals });
        }
    }
    (sigs, rows)
}

/// Callbacks while waiting for the trigger.
pub struct Hooks<'a> {
    /// (status 3:000, triggers seen 3:003, triggers done 3:004) after every poll
    pub on_poll: &'a mut dyn FnMut(u16, u16, u16),
    /// user stop requested
    pub stop: &'a dyn Fn() -> bool,
    /// issue a manual trigger in this poll
    pub manual: &'a mut dyn FnMut() -> bool,
}

/// Wait for the trigger(s), read the trace buffer, decode. `manual_at`: automatic manual
/// trigger after SECONDS, repeated (CLI `--manual`).
#[allow(clippy::too_many_arguments)]
pub fn finish(
    rc: &mut RevealCore,
    core: &Core,
    s: &Settings,
    timeout: Option<f64>,
    interval: f64,
    manual_at: Option<f64>,
    use_ts: bool,
    hooks: &mut Hooks,
) -> Result<Outcome> {
    let segs = core.depth / s.samples;
    let how = rc.wait(s.triggers, segs, timeout, interval, manual_at, hooks.on_poll, hooks.stop, hooks.manual)?;
    match how {
        WaitResult::Timeout => {
            rc.stop()?;
            return Ok(Outcome::NoTrigger { timeout: true });
        }
        WaitResult::Aborted => return Ok(Outcome::NoTrigger { timeout: false }),
        _ => {}
    }
    let (raw, pre, segs) = rc.readout(core, core.sample_width(), s.samples, s.triggers, how == WaitResult::Done)?;
    let pos = pre as i64 - TRIG_PIPELINE as i64;
    let post = (s.samples as i64 - 1 - pre as i64).max(0) as usize;
    let seg_samples = unroll(&raw, s.samples, pre, post, &segs);
    let short: Vec<usize> = seg_samples.iter().enumerate().filter(|(_, (v, _))| v.len() < s.samples).map(|(k, _)| k).collect();
    let mut note = format!("{} trigger(s) x {} samples, trigger at {pos}", segs.len(), s.samples);
    if !short.is_empty() {
        let lens: Vec<String> = short.iter().map(|k| seg_samples[*k].0.len().to_string()).collect();
        let ks: Vec<String> = short.iter().map(|k| k.to_string()).collect();
        note += &format!(
            "; trigger(s) [{}] fired before the pre-trigger buffer was filled: only {} valid samples",
            ks.join(", "),
            lens.join(", ")
        );
    }
    if core.sample_enable {
        note += "; sample enable: trigger point is approximate (+-5 samples)";
    }
    let (signals, rows) = decode(core, &seg_samples, use_ts);
    Ok(Outcome::Captured(Capture { signals, rows, note }))
}
