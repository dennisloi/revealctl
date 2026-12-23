//! Core configuration (.rvl), analyzer settings (.rvs), trigger values.
//!
//! The .rvl (Reveal Inserter) fixes the hardware: trace signals, trigger units, trigger
//! expressions' resources, buffer depth and options. The .rvs (Reveal Analyzer settings)
//! holds the run-time trigger setup, which can also be given on the command line.

use std::collections::HashMap;

use num_bigint::BigUint;
use num_traits::{One, Zero};
use regex::Regex;

use crate::error::{value_err, Error, Result};

// TU operator codes (register 0:n00), verified against Diamond 3.14 (docs/protocol.md)
pub const OP_EQ: u8 = 0;
pub const OP_NE: u8 = 1;
pub const OP_GT: u8 = 2;
pub const OP_GE: u8 = 3;
pub const OP_LT: u8 = 4;
pub const OP_LE: u8 = 5;
pub const OP_RISE: u8 = 6;
pub const OP_FALL: u8 = 7;
pub const OP_SERIAL: u8 = 8;

/// Operator spelling -> code (case-insensitive keys, lower case here).
pub fn operator(s: &str) -> Option<u8> {
    Some(match s.trim().to_lowercase().as_str() {
        "==" | "eq" => OP_EQ,
        "!=" | "ne" => OP_NE,
        ">" | "gt" => OP_GT,
        ">=" | "ge" => OP_GE,
        "<" | "lt" => OP_LT,
        "<=" | "le" => OP_LE,
        "rise" | "rising" | "rising edge" | "posedge" | ".re." => OP_RISE,
        "fall" | "falling" | "falling edge" | "negedge" | ".fe." => OP_FALL,
        "serial" | "serial compare" | ".sc." => OP_SERIAL,
        _ => return None,
    })
}

pub fn op_name(op: u8) -> &'static str {
    match op {
        OP_EQ => "==",
        OP_NE => "!=",
        OP_GT => ">",
        OP_GE => ">=",
        OP_LT => "<",
        OP_LE => "<=",
        OP_RISE => "rising edge",
        OP_FALL => "falling edge",
        _ => "serial compare",
    }
}

pub fn is_edge(op: u8) -> bool {
    op == OP_RISE || op == OP_FALL
}

/// operators that accept x (don't care)
pub fn is_mask_op(op: u8) -> bool {
    op == OP_EQ || op == OP_NE || op == OP_SERIAL
}

pub fn ones(width: usize) -> BigUint {
    (BigUint::one() << width) - BigUint::one()
}

#[derive(Debug, Clone)]
pub struct TraceSignal {
    pub name: String,
    /// trace bit index per signal bit, LSB first
    pub bits: Vec<usize>,
}

#[derive(Debug, Clone)]
pub struct TriggerUnit {
    pub id: u32,
    /// compare width (serial compare: number of serial bits)
    pub width: usize,
    pub signals: String,
    pub name: String,
    /// serial-compare TU (fixed in the Inserter): number of serial bits
    pub serial: usize,
    pub op: u8,
    pub value: BigUint,
    /// 1 = don't care (==, !=, serial)
    pub mask: BigUint,
}

#[derive(Debug, Clone)]
pub struct TriggerExpr {
    pub id: u32,
    pub max_seq: usize,
    pub max_cnt: usize,
    /// 1 = EBR, 0 = slices
    pub resource: u8,
    pub name: String,
    pub expr: String,
    pub enable: bool,
}

#[derive(Debug, Clone)]
pub struct Core {
    pub name: String,
    pub id: u32,
    pub signature: u32,
    pub depth: usize,
    /// user trace bits
    pub width: usize,
    pub trace: Vec<TraceSignal>,
    pub tus: Vec<TriggerUnit>,
    pub tes: Vec<TriggerExpr>,
    /// 1 = multiple trigger capture
    pub capture_mode: u8,
    pub min_samples: usize,
    /// final event counter maximum (0 = not built)
    pub event_cnt: usize,
    /// timestamp bits (0 = none)
    pub timestamp: usize,
    /// trigger signals appended to the trace
    pub inc_trig: bool,
    /// [(name, width)] in TU order (inc_trig)
    pub trig_signals: Vec<(String, usize)>,
    pub sample_enable: bool,
    pub por: bool,
}

impl Core {
    pub fn trig_width(&self) -> usize {
        if self.inc_trig {
            self.trig_signals.iter().map(|(_, w)| w).sum()
        } else {
            0
        }
    }

    /// Bits per stored sample: trace, then trigger signals, then timestamp.
    pub fn sample_width(&self) -> usize {
        self.width + self.trig_width() + self.timestamp
    }

    pub fn max_sequence(&self) -> usize {
        self.tes.iter().map(|t| t.max_seq).max().unwrap_or(1)
    }
}

/// Trigger position: preset or number of samples before the trigger.
#[derive(Debug, Clone, PartialEq)]
pub enum Position {
    Pre,
    Center,
    Post,
    At(usize),
}

impl std::fmt::Display for Position {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Position::Pre => f.write_str("pre"),
            Position::Center => f.write_str("center"),
            Position::Post => f.write_str("post"),
            Position::At(n) => write!(f, "{n}"),
        }
    }
}

/// Run-time trigger setup (what the Analyzer's LA Trigger tab holds).
#[derive(Debug, Clone)]
pub struct Settings {
    pub and_all: bool,
    /// 0/1 = off
    pub final_count: usize,
    /// samples per trigger (0 = buffer depth)
    pub samples: usize,
    /// number of triggers (multiple trigger capture)
    pub triggers: usize,
    pub position: Position,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { and_all: false, final_count: 0, samples: 0, triggers: 1, position: Position::Pre }
    }
}

// ------------------------------------------------------------------ XML helpers
pub(crate) fn child<'a, 'i>(n: roxmltree::Node<'a, 'i>, tag: &str) -> Option<roxmltree::Node<'a, 'i>> {
    n.children().find(|c| c.is_element() && c.has_tag_name(tag))
}

pub(crate) fn children<'a, 'i>(n: roxmltree::Node<'a, 'i>, tag: &'a str) -> impl Iterator<Item = roxmltree::Node<'a, 'i>> + 'a {
    n.children().filter(move |c| c.is_element() && c.has_tag_name(tag))
}

pub(crate) fn xpath<'a, 'i>(n: roxmltree::Node<'a, 'i>, p: &str) -> Option<roxmltree::Node<'a, 'i>> {
    let mut cur = n;
    for part in p.split('/') {
        cur = child(cur, part)?;
    }
    Some(cur)
}

/// Integer attribute; missing or empty (the Inserter writes e.g. NumTrigsCap="") -> default.
pub(crate) fn int_attr(n: Option<roxmltree::Node>, attr: &str, default: i64) -> i64 {
    let v = n.and_then(|n| n.attribute(attr)).unwrap_or("").trim();
    let digits = v.strip_prefix('-').unwrap_or(v);
    if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
        v.parse().unwrap_or(default)
    } else {
        default
    }
}

pub(crate) fn read_xml(path: &str) -> Result<String> {
    std::fs::read_to_string(path).map_err(|e| Error::Io(format!("{path}: {e}")))
}

pub(crate) fn parse_xml<'a>(path: &str, text: &'a str) -> Result<roxmltree::Document<'a>> {
    roxmltree::Document::parse(text).map_err(|e| Error::Value(format!("{path}: {e}")))
}

/// TU Sig attribute -> [(signal, width)]
pub fn sig_list(sigs: &str) -> Vec<(String, usize)> {
    let re = Regex::new(r"^\(BUS\)(.*)\[(\d+):(\d+)\]$").unwrap();
    let mut out = vec![];
    for s in sigs.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        if let Some(m) = re.captures(s) {
            let a: i64 = m[2].parse().unwrap();
            let b: i64 = m[3].parse().unwrap();
            out.push((m[1].to_string(), ((a - b).abs() + 1) as usize));
        } else {
            out.push((s.to_string(), 1));
        }
    }
    out
}

pub fn load_rvl(path: &str, core_id: u32) -> Result<Core> {
    let text = read_xml(path)?;
    let doc = parse_xml(path, &text)?;
    let cores: Vec<_> = doc.descendants().filter(|n| n.has_tag_name("Core")).collect();
    let c = cores
        .iter()
        .find(|c| c.attribute("ID").unwrap_or("0") == core_id.to_string())
        .copied()
        .ok_or_else(|| Error::Value(format!("{path}: no core with ID {core_id}")))?;
    if cores.len() > 1 {
        return value_err(format!("{path}: {} cores - multi-core designs are not supported yet", cores.len()));
    }
    let st = child(c, "Setting").ok_or_else(|| Error::Value(format!("{path}: no <Setting>")))?;
    let tb = child(st, "TraceBuffer").ok_or_else(|| Error::Value(format!("{path}: no <TraceBuffer>")))?;
    let cap = child(st, "Capture");
    let ev = child(st, "Event");
    let clk = child(st, "Clock");
    let por = child(st, "POR");
    let mut core = Core {
        name: c.attribute("Name").unwrap_or("").to_string(),
        id: c.attribute("ID").unwrap_or("0").parse().unwrap_or(0),
        signature: c
            .attribute("Reveal_sig")
            .and_then(|s| s.trim().parse::<i64>().ok())
            .ok_or_else(|| Error::Value(format!("{path}: bad Reveal_sig")))? as u32,
        depth: tb
            .attribute("BufferDepth")
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| Error::Value(format!("{path}: bad BufferDepth")))?,
        width: 0,
        trace: vec![],
        tus: vec![],
        tes: vec![],
        capture_mode: int_attr(cap, "Mode", 0) as u8,
        min_samples: int_attr(cap, "MinSamplesPerTrig", 8) as usize,
        event_cnt: if ev.map(|e| e.attribute("CntEnable") == Some("1")).unwrap_or(false) {
            int_attr(ev, "MaxEventCnt", 0) as usize
        } else {
            0
        },
        timestamp: if tb.attribute("hasTimeStamp").unwrap_or("0") == "1" {
            int_attr(Some(tb), "BitTimeStamp", 0) as usize
        } else {
            0
        },
        inc_trig: tb.attribute("IncTrigSig").unwrap_or("0") == "1",
        trig_signals: vec![],
        sample_enable: clk.map(|c| c.attribute("SampleEnable").unwrap_or("0") == "1").unwrap_or(false),
        por: por.map(|p| p.attribute("TriggerEnable").unwrap_or("0") == "1").unwrap_or(false),
    };
    let bit_re = Regex::new(r"^(.*):(\d+)$").unwrap();
    let mut bit = 0usize;
    if let Some(trace) = xpath(c, "Dataset/Trace") {
        for el in trace.children().filter(|n| n.is_element()) {
            if el.has_tag_name("Bus") {
                // a bus may hold grouped signals and nested buses (Inserter "group"): all bits
                // in document order; a plain bus (all name:i of one signal) is ordered by index
                let sigs: Vec<&str> = el
                    .descendants()
                    .filter(|n| n.has_tag_name("Sig"))
                    .map(|n| n.attribute("Name").unwrap_or(""))
                    .collect();
                let caps: Vec<_> = sigs.iter().map(|n| bit_re.captures(n)).collect();
                let plain = caps.iter().all(|m| m.is_some()) && {
                    let bases: std::collections::HashSet<&str> =
                        caps.iter().map(|m| m.as_ref().unwrap().get(1).unwrap().as_str()).collect();
                    bases.len() == 1
                };
                let mut pos: Vec<usize> = (bit..bit + sigs.len()).collect();
                bit += sigs.len();
                if plain {
                    let mut order: Vec<usize> = (0..sigs.len()).collect();
                    order.sort_by_key(|&k| caps[k].as_ref().unwrap()[2].parse::<u64>().unwrap());
                    pos = order.iter().map(|&k| pos[k]).collect();
                }
                core.trace.push(TraceSignal { name: el.attribute("Name").unwrap_or("").into(), bits: pos });
            } else if el.has_tag_name("Sig") {
                core.trace.push(TraceSignal { name: el.attribute("Name").unwrap_or("").into(), bits: vec![bit] });
                bit += 1;
            }
        }
    }
    core.width = bit;
    let trig = xpath(c, "Dataset/Trigger").ok_or_else(|| Error::Value(format!("{path}: no <Trigger>")))?;
    let mut tu_nodes: Vec<_> = children(trig, "TU").collect();
    for tu in &tu_nodes {
        let sigs = sig_list(tu.attribute("Sig").unwrap_or(""));
        let serial = if tu.attribute("Type").unwrap_or("0") == "1" { int_attr(Some(*tu), "Serialbits", 0) as usize } else { 0 };
        let width = if serial > 0 { serial } else { sigs.iter().map(|(_, w)| w).sum() };
        let id: u32 = tu.attribute("ID").and_then(|s| s.parse().ok()).unwrap_or(0);
        core.tus.push(TriggerUnit {
            id,
            width,
            signals: tu.attribute("Sig").unwrap_or("").trim_end_matches(',').to_string(),
            name: tu.attribute("Name").filter(|s| !s.is_empty()).map(String::from).unwrap_or(format!("TU{id}")),
            serial,
            op: if serial > 0 { OP_SERIAL } else { OP_EQ },
            value: BigUint::zero(),
            mask: BigUint::zero(),
        });
    }
    core.tus.sort_by_key(|t| t.id);
    tu_nodes.sort_by_key(|t| t.attribute("ID").and_then(|s| s.parse::<u32>().ok()).unwrap_or(0));
    let mut seen: Vec<(String, usize)> = vec![];
    for tu in &tu_nodes {
        for sg in sig_list(tu.attribute("Sig").unwrap_or("")) {
            if !seen.contains(&sg) {
                seen.push(sg);
            }
        }
    }
    core.trig_signals = seen;
    for te in children(trig, "TE") {
        let id: u32 = te.attribute("ID").and_then(|s| s.parse().ok()).unwrap_or(0);
        core.tes.push(TriggerExpr {
            id,
            max_seq: int_attr(Some(te), "MaxSequence", 1) as usize,
            max_cnt: int_attr(Some(te), "MaxEvnCnt", 1) as usize,
            resource: int_attr(Some(te), "Resource", 1) as u8,
            name: te.attribute("Name").filter(|s| !s.is_empty()).map(String::from).unwrap_or(format!("TE{id}")),
            expr: te.attribute("Expression").unwrap_or("").to_string(),
            enable: !te.attribute("Expression").unwrap_or("").is_empty(),
        });
    }
    core.tes.sort_by_key(|t| t.id);
    Ok(core)
}

/// '0x12_34', '0x12xx', '0b0100xxxx', '0o17', '4660', or a radix-less digit string with
/// `radix` (0 bin, 1 oct, 2 dec, 3 hex, as stored in .rvs). x/X = don't care.
/// Returns (value, mask).
pub fn parse_value(s: &str, width: usize, radix: Option<u8>) -> Result<(BigUint, BigUint)> {
    let s: String = s.trim().replace('_', "");
    let low = s.to_lowercase();
    let (digits, per): (&str, Option<u32>) = if low.starts_with("0x") {
        (&s[2..], Some(4))
    } else if low.starts_with("0b") {
        (&s[2..], Some(1))
    } else if low.starts_with("0o") {
        (&s[2..], Some(3))
    } else if radix == Some(3) {
        (&s[..], Some(4))
    } else if radix == Some(1) {
        (&s[..], Some(3))
    } else if radix == Some(0)
        || (radix.is_none() && !s.is_empty() && s.chars().all(|c| "01xX".contains(c)) && s.len() == width)
    {
        (&s[..], Some(1))
    } else {
        (&s[..], None)
    };
    let Some(per) = per else {
        if s.is_empty() || !s.chars().all(|c| c.is_ascii_digit()) {
            return value_err(format!("cannot parse value '{s}'"));
        }
        let v: BigUint = s.parse().unwrap();
        if v.bits() as usize > width {
            return value_err(format!("value {s} does not fit in {width} bits"));
        }
        return Ok((v, BigUint::zero()));
    };
    let mut value = BigUint::zero();
    let mut mask = BigUint::zero();
    let base = 1u32 << per;
    for ch in digits.chars() {
        value <<= per as usize;
        mask <<= per as usize;
        if ch == 'x' || ch == 'X' {
            mask |= BigUint::from(base - 1);
        } else {
            let d = ch.to_digit(16).filter(|d| *d < base).ok_or_else(|| Error::Value(format!("cannot parse value '{s}'")))?;
            value |= BigUint::from(d);
        }
    }
    if (&value | &mask).bits() as usize > width {
        return value_err(format!("value '{s}' does not fit in {width} bits"));
    }
    Ok((value, mask))
}

pub fn apply_tu(t: &mut TriggerUnit, op: Option<u8>, value: Option<&str>, radix: Option<u8>) -> Result<()> {
    if let Some(op) = op {
        if t.serial > 0 && op != OP_SERIAL {
            return value_err(format!("{} is a serial-compare TU (operator fixed in the Inserter)", t.name));
        }
        if t.serial == 0 && op == OP_SERIAL {
            return value_err(format!("{}: serial compare must be chosen in the Inserter", t.name));
        }
        t.op = op;
    }
    if let Some(v) = value {
        let (v, mut m) = parse_value(v, t.width, radix)?;
        if !m.is_zero() && !is_mask_op(t.op) {
            return value_err(format!("{}: don't-care bits only allowed with ==, != and serial compare", t.name));
        }
        if is_edge(t.op) {
            m = BigUint::zero();
        }
        t.value = v;
        t.mask = m;
    }
    Ok(())
}

/// TU operators/values, TE expressions/enables and trigger options from a .rvs.
pub fn load_rvs(path: &str, core: &mut Core) -> Result<Settings> {
    let text = read_xml(path)?;
    let doc = parse_xml(path, &text)?;
    let root = doc.root_element();
    let c = root
        .descendants()
        .find(|x| x.has_tag_name("Core") && x.attribute("Name") == Some(core.name.as_str()))
        .ok_or_else(|| Error::Value(format!("{path}: no settings for core {}", core.name)))?;
    let mut s = Settings::default();
    if let Some(cap) = xpath(c, "Setting/Capture") {
        s.samples = int_attr(Some(cap), "SamplesPerTrig", 0).max(0) as usize;
        s.triggers = int_attr(Some(cap), "NumTrigsCap", 1).max(1) as usize;
        if s.samples <= 1 {
            s.samples = 0;
        }
    }
    if let Some(ev) = xpath(c, "Setting/Event") {
        if int_attr(Some(ev), "CntEnableRun", 0) == 1 {
            s.final_count = int_attr(Some(ev), "EventCnt", 0).max(0) as usize;
        }
    }
    if let Some(ts) = xpath(c, "Setting/TrigSetting") {
        s.and_all = int_attr(Some(ts), "AND_ALL", 0) == 1;
    }
    // token sets (boolean signals, named values): Radix="RVL_..." and Value = token name
    let mut tokens: HashMap<String, HashMap<String, String>> = HashMap::new();
    for tk in children(root, "Token") {
        let m = children(tk, "entry")
            .map(|e| (e.attribute("key").unwrap_or("").to_string(), e.attribute("value").unwrap_or("").to_string()))
            .collect();
        tokens.insert(tk.attribute("name").unwrap_or("").to_string(), m);
    }
    if let Some(trig) = xpath(c, "Dataset/Trigger") {
        for tu in children(trig, "TU") {
            let id: u32 = tu.attribute("ID").and_then(|s| s.parse().ok()).unwrap_or(0);
            let Some(t) = core.tus.iter_mut().find(|t| t.id == id) else { continue };
            if let Some(n) = tu.attribute("Name").filter(|s| !s.is_empty()) {
                t.name = n.to_string();
            }
            let mut value = tu.attribute("Value").unwrap_or("0").to_string();
            let mut radix = tu.attribute("Radix").unwrap_or("0").to_string();
            if let Some(tok) = tokens.get(&radix) {
                value = tok.get(&value).cloned().unwrap_or(value);
                if value.is_empty() {
                    value = "0".into();
                }
                radix = "0".into();
            }
            let r: u8 = radix.parse().unwrap_or(0);
            apply_tu(t, Some(int_attr(Some(tu), "Operator", 0) as u8), Some(&value), Some(r))?;
        }
        for te in children(trig, "TE") {
            let id: u32 = te.attribute("ID").and_then(|s| s.parse().ok()).unwrap_or(0);
            let Some(t) = core.tes.iter_mut().find(|t| t.id == id) else { continue };
            if let Some(n) = te.attribute("Name").filter(|s| !s.is_empty()) {
                t.name = n.to_string();
            }
            t.expr = te.attribute("Expression").unwrap_or("").to_string();
            t.enable = int_attr(Some(te), "Enable", 1) == 1;
        }
    }
    Ok(s)
}
